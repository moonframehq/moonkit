//! Translate runner callbacks immediately. The ACP writer has its own
//! bounded queue. Streamed deltas wait for capacity without blocking cancellation.

use std::{
    collections::HashMap,
    ops::ControlFlow,
    path::Path,
    sync::{
        Arc, LazyLock, Mutex, OnceLock,
        atomic::{AtomicBool, AtomicI64, AtomicU64, Ordering},
    },
};

use {
    acp::v1 as wire,
    moonkit_harness::{Approval, RunnerEvent, ToolExecution, ToolOutcome},
    moonkit_llm::{ChatMessage, ToolCall, Usage, UserContent},
    moonkit_provider_setup::CancellationToken,
    serde_json::{Value, json},
    tokio::sync::oneshot,
    uuid::Uuid,
};

use {
    super::{Duration, Outbox, Response, children, jobs, mcp, out, session, steer, tools},
    crate::harness::Out,
};

// Never recycle an approval id across prompts. A late reply to a cancelled
// turn must not be able to approve the next turn's first tool.
// A replacement worker starts a fresh numeric range too. Leave ample
// headroom for increments within the exact integer range of JSON clients.
static NEXT: LazyLock<AtomicI64> =
    LazyLock::new(|| AtomicI64::new((Uuid::new_v4().as_u128() >> 80) as i64));

struct Card {
    id: String,
    diff: Option<wire::ToolCallContent>,
}

// Withdrawing a dropped permission prevents a stopped child from leaving
// an actionable grant in the parent. Remove it before replying so that the
// cancellation response cannot cancel an unrelated running child.
struct Pending<'a, 'b>(&'a Host<'b>, i64);
impl Drop for Pending<'_, '_> {
    fn drop(&mut self) {
        if self
            .0
            .pending
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .remove(&self.1)
            .is_some()
        {
            let _ = self.0.output.notify(
                "$/cancel_request",
                &wire::CancelRequestNotification::new(wire::RequestId::Number(self.1)),
            );
        }
    }
}

#[derive(Clone, Copy)]
pub(super) enum ConsentScope {
    Once,
    Chat,
}

pub(super) struct Host<'a> {
    pub(super) resumed: bool,
    pub(super) id: &'a str,
    cwd: &'a Path,
    output: &'a Outbox,
    pub(super) children: children::Children,
    pub(super) jobs: Option<jobs::Jobs>,
    pub(super) effects: Option<Arc<super::effects::Effects>>,
    target: Mutex<Option<jobs::Target>>,
    launches: AtomicU64,
    pub(super) destination: Mutex<String>,
    pub(super) summarizing: Mutex<Option<moonkit_llm::ProviderIdentity>>,
    stopped: CancellationToken,
    pending: Mutex<HashMap<i64, oneshot::Sender<bool>>>,
    // Provider IDs can repeat across turns. ACP requires a session-unique
    // ID shared by the permission request and the corresponding activity.
    calls: Mutex<HashMap<String, Card>>,
    guidance: Mutex<Vec<(Uuid, String)>>,
    staged: Mutex<Vec<Uuid>>,
    pub(super) journal: super::journal::Journal,
    pub(super) continuation: super::continuity::Continuation,
    pub(super) revision: OnceLock<Arc<super::routing::Revision>>,
    pub(super) answered: AtomicBool,
    exposed: AtomicBool,
    pub(super) committed: OnceLock<Value>,
    servers: OnceLock<mcp::Tools>,
    window: AtomicU64,
    streamed: AtomicBool,
}

impl<'a> Host<'a> {
    pub(super) fn new(id: &'a str, cwd: &'a Path, output: &'a Outbox) -> Self {
        Self {
            resumed: false,
            id,
            cwd,
            output,
            children: Default::default(),
            jobs: None,
            effects: None,
            target: Mutex::new(None),
            launches: AtomicU64::new(0),
            destination: Default::default(),
            summarizing: Default::default(),
            stopped: CancellationToken::new(),
            pending: Mutex::default(),
            calls: Mutex::default(),
            guidance: Mutex::default(),
            staged: Mutex::default(),
            journal: Default::default(),
            continuation: Default::default(),
            revision: OnceLock::new(),
            answered: AtomicBool::new(false),
            exposed: AtomicBool::new(false),
            committed: OnceLock::new(),
            servers: OnceLock::new(),
            window: AtomicU64::new(0),
            streamed: AtomicBool::new(false),
        }
    }

    pub(super) fn context_window(&self, size: u32) {
        self.window.store(size.into(), Ordering::Relaxed);
    }

    pub(super) async fn connect(&self, session: &mut session::Session) {
        let tools = match session.builtins.take() {
            Some(tools) => tools,
            None => mcp::Tools::connect(self.cwd, &session.servers).await,
        };
        if tools.unavailable {
            self.emit(out::notice(
                self.id,
                wire::NoticeSeverity::Warning,
                "Some MCP tools were unavailable",
            ));
        }
        let _ = self.servers.set(tools);
    }

    pub(super) fn bind_jobs(&self, choice: &str, provider: Arc<dyn moonkit_llm::LlmProvider>) {
        *self
            .target
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(jobs::Target {
            choice: choice.to_owned(),
            provider,
        });
    }

    pub(super) fn schemas(&self) -> Vec<Value> {
        let mut schemas = tools::schemas();
        schemas.push(moonkit_harness::spawn_agent_schema());
        if self.jobs.is_some() {
            schemas.extend(jobs::schemas());
        }
        if let Some(tools) = self.servers.get() {
            schemas.extend(tools.schemas());
        }
        schemas
    }

    pub(super) fn cancelled_response(&self) -> Response {
        Ok(self
            .committed
            .get()
            .cloned()
            .unwrap_or_else(|| json!({"stopReason":"cancelled"})))
    }

    pub(super) fn interrupted(&self, error: wire::Error, saved: bool) -> wire::Error {
        if self.committed.get().is_none()
            && (saved
                || self.exposed.load(Ordering::Relaxed)
                || self.answered.load(Ordering::Relaxed)
                || self.effects.as_ref().is_some_and(|e| e.pending()))
        {
            return error.data(json!({"sheprd_moltis_interrupted":true}));
        }
        error
    }

    fn text(&self, text: String) {
        self.exposed.store(true, Ordering::Relaxed);
        let Out { method, params } = out::chunk(self.id, false, &text, None);
        if self
            .output
            .notify_recorded(&method, &params, self.journal.delta(text))
            .is_err()
        {
            self.stopped.cancel();
        }
    }

    pub(super) fn emit(&self, event: Out) {
        let result = self.output.notify(&event.method, &event.params);
        if result.is_err() {
            self.stopped.cancel();
        }
    }

    pub(super) fn prepare_end(&self) {
        let _ = self
            .output
            .notify(crate::protocol::PREPARE_END, &json!({"sessionId": self.id}));
    }

    pub(super) fn options(&self, options: &[wire::SessionConfigOption]) {
        if self
            .output
            .notify(
                "session/update",
                &json!({"sessionId":self.id,"update":{
                    "sessionUpdate":"config_option_update","configOptions":options
                }}),
            )
            .is_err()
        {
            self.stopped.cancel();
        }
    }

    // A restarted outer chat may issue the same permission number again.
    // Bind both choices to this worker request so a delayed answer cannot
    // act on a different tool or destination. Preserve fresh-chat IDs.
    fn option_id(&self, action: &str, id: i64) -> String {
        if self.resumed {
            format!("{action}-{id}")
        } else {
            action.to_owned()
        }
    }

    pub(super) fn answer(&self, id: wire::RequestId, response: &Response) -> ControlFlow<()> {
        let wire::RequestId::Number(number) = id else {
            return ControlFlow::Continue(());
        };
        let mut pending = self
            .pending
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let Some(answer) = pending.remove(&number) else {
            return ControlFlow::Continue(());
        };
        // The session cancels open permissions before sending session/cancel.
        // Treating this as a denial can start a follow-up request in between.
        let Some(option) = out::selected(response) else {
            return ControlFlow::Break(());
        };
        let allowed = option == self.option_id("allow", number);
        if !allowed && option != self.option_id("deny", number) {
            return ControlFlow::Break(());
        }
        let _ = answer.send(allowed);
        ControlFlow::Continue(())
    }

    pub(super) fn queue(&self, params: Value) -> Response {
        let request: steer::Steer =
            serde_json::from_value(params).map_err(|_| wire::Error::invalid_params())?;
        if request.session_id != self.id {
            return Err(wire::Error::invalid_params());
        }
        let ChatMessage::User {
            content: UserContent::Text(text),
            ..
        } = session::message(request.prompt)?
        else {
            return Err(out::failure("Queue attachments for the next turn"));
        };
        let mut queue = self
            .guidance
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if queue.len() >= 32 || text.len() > 128 * 1024 {
            return Err(out::failure("Too much queued guidance"));
        }
        queue.push((request.id, text));
        Ok(json!({}))
    }

    fn call_id(&self, id: &str, name: &str, arguments: &Value) -> String {
        let mut calls = self
            .calls
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        calls
            .entry(id.to_owned())
            .or_insert_with(|| Card {
                id: Uuid::new_v4().to_string(),
                diff: tools::diff(name, arguments),
            })
            .id
            .clone()
    }

    pub(super) fn existing_card(&self, id: &str) -> Option<String> {
        self.calls
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .get(id)
            .map(|card| card.id.clone())
    }

    pub(super) fn finish(&mut self, session: &mut session::Session) {
        if let Some(tools) = self.servers.take() {
            session.builtins = tools.into_builtins();
        }
        self.children.finish(self);
        for (_, card) in self
            .calls
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .drain()
        {
            self.complete_card(card, false, "Tool interrupted");
        }
        for id in self
            .staged
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .drain(..)
        {
            self.emit(steer::unsteered(self.id, id));
        }
        for (id, _) in self
            .guidance
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .drain(..)
        {
            self.emit(steer::unsteered(self.id, id));
        }
    }

    pub(super) fn start(&self, id: &str, name: &str, arguments: &Value) {
        let (title, kind) = tools::describe(name, arguments);
        let call = wire::ToolCall::new(self.call_id(id, name, arguments), title)
            .kind(kind)
            .status(wire::ToolCallStatus::InProgress)
            .raw_input(arguments.clone());
        let path = match name {
            "multi_edit" => match (arguments.get("path"), arguments.get("file_path")) {
                (Some(path), None) | (None, Some(path)) => path.as_str(),
                _ => None,
            },
            "read_file" | "edit_file" | "write_file" => arguments["path"].as_str(),
            _ => None,
        };
        let call = if let Some(path) = path {
            call.locations(vec![wire::ToolCallLocation::new(path.to_owned())])
        } else {
            call
        };
        let call = if let Some(parent) = self.children.parent(id) {
            call.meta(
                crate::project::Tag {
                    parent: Some(parent),
                    ..Default::default()
                }
                .meta(),
            )
        } else {
            call
        };
        self.emit(out::update(self.id, wire::SessionUpdate::ToolCall(call)));
    }

    pub(super) fn end(&self, id: &str, success: bool, content: &str) {
        if let Some(card) = self
            .calls
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .remove(id)
        {
            self.complete_card(card, success, content);
        }
    }

    fn complete_card(&self, card: Card, success: bool, content: &str) {
        let status = if success {
            wire::ToolCallStatus::Completed
        } else {
            wire::ToolCallStatus::Failed
        };
        let block = match card.diff {
            Some(diff) if success => diff,
            _ => out::text(&content[..content.floor_char_boundary(50_000)]),
        };
        let fields = wire::ToolCallUpdateFields::new()
            .status(status)
            .content(vec![block]);
        self.emit(out::update(
            self.id,
            wire::SessionUpdate::ToolCallUpdate(wire::ToolCallUpdate::new(card.id, fields)),
        ));
    }

    pub(super) fn title(&self, title: String) {
        self.emit(out::update(
            self.id,
            wire::SessionUpdate::SessionInfoUpdate(wire::SessionInfoUpdate::new().title(title)),
        ));
    }

    pub(super) async fn confirm_scope(&self, title: String, scope: ConsentScope) -> bool {
        let id = Uuid::new_v4().to_string();
        let fields = wire::ToolCallUpdateFields::new()
            .title(title.clone())
            .content(vec![out::text(&title)]);
        let call = self.call_id(&id, "confirm_route", &Value::Null);
        let allow = self
            .ask(wire::ToolCallUpdate::new(call, fields), match scope {
                ConsentScope::Chat => "Allow for this chat",
                ConsentScope::Once => "Allow once",
            })
            .await;
        self.end(&id, allow, match (scope, allow) {
            (ConsentScope::Once, true) => "Request approved",
            (ConsentScope::Once, false) => "Request declined",
            (ConsentScope::Chat, true) => "Destinations approved for this chat",
            (ConsentScope::Chat, false) => "Destinations declined",
        });
        allow
    }

    pub(super) async fn review_effects(&self, title: String) -> bool {
        let id = Uuid::new_v4().to_string();
        let fields = wire::ToolCallUpdateFields::new()
            .title(title.clone())
            .content(vec![out::text(&title)]);
        let card = self.call_id(&id, "review_workspace", &Value::Null);
        let reviewed = self
            .ask(
                wire::ToolCallUpdate::new(card, fields),
                "I checked · send the new message",
            )
            .await;
        self.end(
            &id,
            reviewed,
            if reviewed {
                "Review acknowledged. No tools were repeated."
            } else {
                "Recovery paused."
            },
        );
        reviewed
    }

    async fn ask(&self, call: wire::ToolCallUpdate, label: &str) -> bool {
        let id = NEXT.fetch_add(1, Ordering::Relaxed);
        let (send, receive) = oneshot::channel();
        self.pending
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .insert(id, send);
        let request = wire::RequestPermissionRequest::new(self.id.to_owned(), call, vec![
            out::manual(wire::PermissionOption::new(
                self.option_id("allow", id),
                label,
                wire::PermissionOptionKind::AllowOnce,
            )),
            wire::PermissionOption::new(
                self.option_id("deny", id),
                "Deny",
                wire::PermissionOptionKind::RejectOnce,
            ),
        ])
        .meta(serde_json::Map::from_iter([(
            out::MANUAL.to_owned(),
            Value::Bool(true),
        )]));
        if self
            .output
            .request(id, "session/request_permission", &request)
            .is_err()
        {
            self.stopped.cancel();
            return false;
        }
        let _pending = Pending(self, id);
        let decision = tokio::time::timeout(Duration::from_secs(120), receive).await;
        !self.stopped.is_cancelled() && matches!(decision, Ok(Ok(true)))
    }

    pub(super) fn warning(&self, text: impl Into<String>) {
        self.emit(out::notice(self.id, wire::NoticeSeverity::Warning, text));
    }

    pub(super) fn notice(&self, text: impl Into<String>) {
        self.emit(out::notice(self.id, wire::NoticeSeverity::Info, text));
    }
}

fn input(usage: &Usage) -> u64 {
    u64::from(usage.input_tokens)
        + u64::from(usage.cache_read_tokens)
        + u64::from(usage.cache_write_tokens)
}

// A provider can finish without sending usage. Moonkit's empty accumulator
// then contains zeros, even for a nonempty answer.
pub(super) fn total_tokens(usage: &Usage) -> Option<u64> {
    let total = input(usage) + u64::from(usage.output_tokens);
    (total > 0).then_some(total)
}

pub(super) fn usage(usage: &Usage) -> Option<Value> {
    let total = total_tokens(usage)?;
    Some(
        json!({"inputTokens":input(usage), "outputTokens":usage.output_tokens,
        "cachedReadTokens":usage.cache_read_tokens, "cachedWriteTokens":usage.cache_write_tokens,
        "totalTokens":total}),
    )
}

#[async_trait::async_trait]
impl moonkit_harness::Host for Host<'_> {
    async fn stream_delta(&self, event: RunnerEvent) {
        #[allow(
            clippy::wildcard_enum_match_arm,
            reason = "Forward all non-streamed events to the synchronous handler"
        )]
        let (thought, text) = match event {
            RunnerEvent::TextDelta(text) => {
                self.streamed.store(true, Ordering::Relaxed);
                (false, text)
            },
            RunnerEvent::ThinkingText(text) => (true, text),
            other => return self.event(other),
        };
        self.exposed.store(true, Ordering::Relaxed);
        let Out { method, params } = out::chunk(self.id, thought, &text, None);
        let delta = if thought {
            None
        } else {
            self.journal.delta(text)
        };
        if self
            .output
            .stream_recorded(&method, &params, delta)
            .await
            .is_err()
        {
            self.stopped.cancel();
        }
    }

    fn event(&self, event: RunnerEvent) {
        use RunnerEvent as E;
        #[allow(
            clippy::wildcard_enum_match_arm,
            reason = "Only project events with a public ACP representation"
        )]
        match event {
            E::SubAgentStart {
                id, task, model, ..
            } => self.children.started(self, &id, &task, &model),
            E::SubAgentEnd {
                id,
                outcome,
                tool_calls_made,
                ..
            } => self.children.ended(self, &id, outcome, tool_calls_made),
            E::Iteration(_) => self.streamed.store(false, Ordering::Relaxed),
            E::TextDelta(text) => {
                self.streamed.store(true, Ordering::Relaxed);
                self.text(text);
            },
            E::FinalText(text) | E::ProgressText(text)
                if !text.is_empty() && !self.streamed.swap(true, Ordering::Relaxed) =>
            {
                self.text(text);
            },
            E::ThinkingText(text) => {
                self.exposed.store(true, Ordering::Relaxed);
                self.emit(out::chunk(self.id, true, &text, None));
            },
            E::ToolCallStart {
                id,
                name,
                arguments,
                ..
            } => self.start(&id, &name, &arguments),
            E::ToolCallEnd {
                id,
                success,
                error,
                result,
                ..
            } => {
                let text = error
                    .or_else(|| {
                        result.map(|value| {
                            if let Value::String(text) = value {
                                text
                            } else {
                                value.to_string()
                            }
                        })
                    })
                    .unwrap_or_default();
                self.end(&id, success, &text);
            },
            E::ToolCallRejected {
                id,
                name,
                arguments,
                error,
            } => {
                self.start(&id, &name, &arguments);
                self.end(&id, false, &error);
            },
            E::Usage { usage, .. } => {
                let size = self.window.load(Ordering::Relaxed);
                if size != 0
                    && let Some(used) = total_tokens(&usage)
                {
                    self.emit(out::update(
                        self.id,
                        wire::SessionUpdate::UsageUpdate(wire::UsageUpdate::new(used, size)),
                    ));
                }
            },
            E::RetryingAfterError { delay_ms, .. } => {
                self.notice(format!("Retrying in {delay_ms} ms"))
            },
            E::Compacted => self.notice(crate::project::COMPACTED),
            E::AutoContinue { .. } => self.notice("Continuing after tool use"),
            E::LoopInterventionFired { .. } => self.notice("Detected a repeated tool call"),
            _ => {},
        }
    }

    async fn sleep(&self, delay: Duration) {
        tokio::time::sleep(delay).await;
    }

    async fn cancelled(&self) {
        self.stopped.cancelled().await;
    }

    async fn steer(&self) -> Vec<String> {
        let mut queue = self
            .guidance
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let mut staged = self
            .staged
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        queue
            .drain(..)
            .map(|(id, text)| {
                staged.push(id);
                text
            })
            .collect()
    }

    async fn checkpoint(&self, messages: &[ChatMessage]) -> moonkit_harness::Result<()> {
        // A steer is taken only once the durable conversation contains it.
        // finish returns any untaken prompts to the parent's queue.
        let Some(effects) = self.effects.as_ref().filter(|e| e.can_checkpoint()) else {
            return Err(super::routing::Block::Uncertain.into());
        };
        let (path, checkpoint) = self.continuation.checkpoint(messages).await?;
        effects.checkpointed();
        for id in self
            .staged
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .drain(..)
        {
            self.emit(steer::steered(self.id, id));
        }
        self.journal
            .start(&path, self.id, checkpoint, None)
            .await
            .map_err(|_| super::routing::Block::Storage.into())
    }

    fn delegation(&self) -> Option<moonkit_harness::Delegation> {
        Some(children::policy())
    }

    async fn child_cancelled(&self, id: &str) {
        self.children.cancelled(id).await;
    }

    fn child_tool(&self, id: &str, call: &ToolCall) {
        self.children.step(id, &call.id);
    }

    fn child_event(&self, id: &str, event: RunnerEvent) {
        self.children.event(self, id, event);
    }

    async fn approve(&self, call: &ToolCall) -> Approval {
        let denied = || Approval::Deny("Permission denied or expired".into());
        if !self.children.allowed(call)
            || self.stopped.is_cancelled()
            || call.arguments.to_string().len() > 48 * 1024
        {
            return denied();
        }
        let (mut title, kind) = tools::describe(&call.name, &call.arguments);
        if jobs::handles(&call.name) {
            let destination = self
                .destination
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let Some(question) = jobs::question(call, &destination) else {
                return denied();
            };
            title = question;
        } else if call.name == children::SPAWN {
            let destination = self
                .destination
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if destination.is_empty() {
                return denied();
            }
            title = format!(
                "Run one foreground subagent on {destination}? The task and supplied context will be shared there. Workspace reads require separate approval.\n{}",
                call.arguments
            );
        } else if self.children.parent(&call.id).is_some() {
            title = format!("Subagent · {title}");
            self.start(&call.id, &call.name, &call.arguments);
        }
        let fields = wire::ToolCallUpdateFields::new()
            .title(title)
            .kind(kind)
            .raw_input(call.arguments.clone())
            .content(vec![
                tools::diff(&call.name, &call.arguments)
                    .unwrap_or_else(|| out::text(&call.arguments.to_string())),
            ]);
        let update =
            wire::ToolCallUpdate::new(self.call_id(&call.id, &call.name, &call.arguments), fields);
        if !self.ask(update, "Allow once").await {
            return denied();
        }
        // A provider can be removed while a user is reviewing the tool.
        let Some(revision) = self.revision.get() else {
            return denied();
        };
        if revision.check().await.is_err() {
            return denied();
        }
        Approval::Allow
    }

    async fn summary_provider(
        &self,
        _: &moonkit_llm::ProviderIdentity,
        requested: Option<&str>,
    ) -> moonkit_harness::Result<Option<Arc<dyn moonkit_llm::LlmProvider>>> {
        self.summary_model(requested).await
    }

    async fn before_llm_call(
        &self,
        provider: &moonkit_llm::ProviderIdentity,
        messages: &mut Vec<ChatMessage>,
        tools: &[Value],
    ) -> moonkit_harness::Result<()> {
        let Some(revision) = self.revision.get() else {
            return Err(moonkit_harness::Error::Blocked(
                "Missing provider selection".into(),
            ));
        };
        self.protect_summary(provider, messages, tools)?;
        revision.check().await
    }

    async fn after_llm_call(
        &self,
        _: &moonkit_llm::ProviderIdentity,
        _: &moonkit_llm::CompletionResponse,
    ) -> moonkit_harness::Result<()> {
        self.answered.store(true, Ordering::Relaxed);
        Ok(())
    }

    async fn after_tool_call(&self, call: &ToolCall, execution: ToolExecution<'_>) {
        if call.name != children::SPAWN && call.name != jobs::SPAWN {
            return;
        }
        // ToolCallEnd arrives in model order after the whole batch. Close a
        // completed or over-limit spawn now even if a sibling is still busy.
        // The later event cannot close it twice because end removes the card.
        match execution {
            ToolExecution::Error(error) => self.end(&call.id, false, error),
            ToolExecution::Success(value) => self.end(&call.id, true, &value.to_string()),
            ToolExecution::LogicalFailure(value) => self.end(&call.id, false, &value.to_string()),
        }
    }

    async fn execute(&self, call: &ToolCall) -> ToolOutcome {
        if self.stopped.is_cancelled() || !self.children.allowed(call) {
            return ToolOutcome::Failure("Cancelled".into());
        }
        if jobs::handles(&call.name) {
            let target = self
                .target
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .clone();
            let (Some(target), Some(jobs), Some(card), Some(revision)) = (
                target,
                &self.jobs,
                self.existing_card(&call.id),
                self.revision.get(),
            ) else {
                return ToolOutcome::Failure("Background tasks unavailable".into());
            };
            if call.name == jobs::SPAWN && self.launches.fetch_add(1, Ordering::Relaxed) >= 4 {
                return ToolOutcome::Failure("Background task limit reached for this turn".into());
            }
            return jobs.dispatch(call, card, target, revision.clone()).await;
        }
        let (Some(effects), Some(revision)) = (self.effects.as_ref(), self.revision.get()) else {
            return ToolOutcome::Failure(super::effects::UNAVAILABLE.into());
        };
        let lease = match effects.begin(call, revision).await {
            Ok(lease) => lease,
            Err(error) => {
                self.warning(error.message.to_string());
                return ToolOutcome::Failure(
                    "Could not record or authorize this action. The tool was not run.".into(),
                );
            },
        };
        let tracked = lease.is_some();
        let outcome = if let Some(servers) = self.servers.get()
            && let Some(outcome) = servers.call(call).await
        {
            match outcome {
                mcp::Dispatch::NotSent => ToolOutcome::Failure("MCP server unavailable".into()),
                mcp::Dispatch::Returned(result) => result,
                mcp::Dispatch::Uncertain => {
                    return ToolOutcome::Failure(super::effects::UNCERTAIN.into());
                },
            }
        } else {
            match tools::execute(self.cwd, call, lease).await {
                Ok(value) if call.name == "run_command" && value["exitCode"] != 0 => {
                    ToolOutcome::Failure(value.to_string())
                },
                Ok(value) => ToolOutcome::Success(value),
                Err(error) if error.get_ref().is_some_and(|e| e.is::<tools::Uncertain>()) => {
                    // Keep this action outstanding until the user reviews
                    // the workspace. A failed tool result alone would let
                    // the next checkpoint retire the pending record.
                    return ToolOutcome::Failure(error.to_string());
                },
                Err(error) => ToolOutcome::Failure(error.to_string()),
            }
        };
        if tracked {
            effects.returned();
        }
        outcome
    }
}

#[cfg(test)]
mod tests;
