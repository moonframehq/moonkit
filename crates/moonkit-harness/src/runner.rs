use std::{borrow::Cow, future::pending, sync::Arc};

use {
    futures::future::{BoxFuture, Either, FutureExt, Shared, select},
    moonkit_llm::{
        ChatMessage, CompletionResponse, Error as ModelError, LlmProvider, ProviderIdentity,
        ToolRegistryMode,
    },
};

use crate::{
    AgentRunResult, Certainty, Error, Host, NextStep, PendingTools, Result, RunRecorder, RunState,
    RunnerEvent, SettledTool, StateError, ToolAudience, ToolCatalog, Turn,
    chain::{Chain, ChainState, Reply},
    child::{Parent, Scope, Tally, tally},
    clock::Clock,
    context::{self, OmittedImages},
    cooldown::Destination,
    helpers::*,
    past::Past,
    registry::{Registry, RequestTools},
    response_sanitizer::{clean_response, recover_tool_calls_from_content},
    state::{Offered, Progress},
    tool_loop_detector::InterventionStage,
    tool_parsing::{looks_like_failed_tool_call, parse_tool_calls_from_text},
    tools,
    transcript::{Conversation, Transcript},
};

// Recheck the same cancellation future before dispatch. A host hook can
// cancel during an immediately-ready attempt without yielding to select.
pub(super) type Stop<'a> = Shared<BoxFuture<'a, Error>>;
pub(super) fn check_stop(stop: &Stop<'_>) -> Result<()> {
    match stop.clone().now_or_never() {
        Some(error) => Err(error),
        None => Ok(()),
    }
}

/// Run one complete turn. Cancellation drops all in-flight work. Every
/// returned result has exactly one corresponding Finished event.
pub async fn run(turn: Turn, host: &dyn Host) -> Result<AgentRunResult> {
    let scope = root(host, Tally::default());
    run_scoped(turn, host, scope.as_ref()).await
}

/// Run with a fresh lazy registry, filtered by audience and
/// `turn.controls.active_tools`. Leave [Turn::tools] empty. An empty
/// effective subset also disables discovery. Activated tools become
/// visible in later iterations only. Approval remains mandatory.
pub async fn run_lazy(
    mut turn: Turn,
    host: &dyn Host,
    catalog: &ToolCatalog,
    audience: ToolAudience,
) -> Result<AgentRunResult> {
    turn.registry_mode = ToolRegistryMode::Lazy;
    let scope = root(host, Tally::default());
    launch(
        turn,
        host,
        scope.as_ref(),
        Some((catalog, audience)),
        Start::Past(Past::default()),
    )
    .await
}

/// [run] in a conversation that has a log. [Turn::messages] holds only what is
/// new, and the log grows by that and by what the run adds. Earlier messages
/// keep their owners. See the crate documentation.
///
/// To rewrite the past instead, start with [run] and the whole conversation,
/// which begins a new log. Pass an empty [Past] to only count time as spent.
pub async fn run_after(turn: Turn, host: &dyn Host, past: Past) -> Result<AgentRunResult> {
    let scope = root(host, Tally::default());
    launch(turn, host, scope.as_ref(), None, Start::Past(past)).await
}

/// [run_after] with the registry of [run_lazy].
pub async fn run_lazy_after(
    mut turn: Turn,
    host: &dyn Host,
    catalog: &ToolCatalog,
    audience: ToolAudience,
    past: Past,
) -> Result<AgentRunResult> {
    turn.registry_mode = ToolRegistryMode::Lazy;
    let scope = root(host, Tally::default());
    let catalog = Some((catalog, audience));
    launch(turn, host, scope.as_ref(), catalog, Start::Past(past)).await
}

/// Continue a saved run at its next step. Supply the providers in the same
/// slots, the current tools and controls, and no messages: the state holds
/// the conversation. Its limits replace [Turn::limits], and its timeout
/// counts only active time. Every provider that owns part of the history
/// must be the same one. Other fallbacks may change.
///
/// No saved request repeats, and events already sent do not either.
/// [Host::before_agent_start] is not called again. Calls of a saved batch run
/// with the usual validation and approval against the current tools, unless
/// [RunState::settle] holds their outcome. The host must settle or clear
/// every call it dispatched before. See [StateError::UncertainCall].
pub async fn resume(turn: Turn, host: &dyn Host, state: RunState<'_>) -> Result<AgentRunResult> {
    let scope = root(host, state.children.clone());
    launch(
        turn,
        host,
        scope.as_ref(),
        None,
        Start::State(Box::new(state)),
    )
    .await
}

/// [resume] for a run started with [run_lazy]. Tools the run activated stay
/// visible while the filtered catalog holds them from the same source.
pub async fn resume_lazy(
    mut turn: Turn,
    host: &dyn Host,
    catalog: &ToolCatalog,
    audience: ToolAudience,
    state: RunState<'_>,
) -> Result<AgentRunResult> {
    turn.registry_mode = ToolRegistryMode::Lazy;
    let scope = root(host, state.children.clone());
    let catalog = Some((catalog, audience));
    launch(
        turn,
        host,
        scope.as_ref(),
        catalog,
        Start::State(Box::new(state)),
    )
    .await
}

fn root(host: &dyn Host, tally: Tally) -> Option<Scope<'_>> {
    host.delegation()
        .map(|config| Scope::root(host, config, tally))
}

pub(super) fn run_scoped<'a>(
    turn: Turn,
    host: &'a dyn Host,
    scope: Option<&'a Scope<'a>>,
) -> BoxFuture<'a, Result<AgentRunResult>> {
    launch(turn, host, scope, None, Start::Past(Past::default()))
}

/// Where a run takes up its conversation.
enum Start<'a> {
    Past(Past),
    State(Box<RunState<'a>>),
}

fn launch<'a>(
    turn: Turn,
    host: &'a dyn Host,
    scope: Option<&'a Scope<'a>>,
    catalog: Option<(&'a ToolCatalog, ToolAudience)>,
    from: Start<'a>,
) -> BoxFuture<'a, Result<AgentRunResult>> {
    Box::pin(async move {
        let (timeout, spent) = match &from {
            Start::State(state) => (state.limits.timeout, state.active),
            Start::Past(past) => (turn.limits.timeout, past.spent),
        };
        let saver = host.run_recorder().map(|recorder| {
            Arc::new(Saver {
                recorder,
                clock: Clock::new(host, spent),
            })
        });
        let timer = saver.clone();
        let deadline = async {
            let Some(timeout) = timeout else {
                return pending().await;
            };
            if let Some(saver) = timer {
                return saver.clock.spent(timeout).await;
            }
            // Nothing is left to wait for once the saved run used it all.
            if spent.is_zero() || spent < timeout {
                host.sleep(timeout.saturating_sub(spent)).await;
            }
        };
        let stop = select(host.cancelled(), Box::pin(deadline))
            .map(|reason| match reason {
                Either::Left(_) => Error::Cancelled,
                Either::Right(_) => Error::Timeout,
            })
            .boxed()
            .shared();
        let result = match select(
            stop.clone(),
            Box::pin(run_loop(turn, host, scope, stop, saver, catalog, from)),
        )
        .await
        {
            Either::Left((error, _)) => Err(error),
            Either::Right((result, _)) => result,
        };
        host.event(RunnerEvent::Finished(
            result.as_ref().map(|_| ()).map_err(Clone::clone),
        ));
        result
    })
}

async fn run_loop<'a>(
    turn: Turn,
    host: &'a dyn Host,
    scope: Option<&'a Scope<'a>>,
    stop: Stop<'a>,
    saver: Option<Arc<Saver<'a>>>,
    catalog: Option<(&ToolCatalog, ToolAudience)>,
    from: Start<'_>,
) -> Result<AgentRunResult> {
    let (mut run, mut accepted) = match from {
        Start::State(state) => {
            Run::restore(turn, host, scope, stop, saver, catalog, *state).await?
        },
        Start::Past(past) => (
            Run::start(turn, host, scope, stop, saver, catalog, past).await?,
            None,
        ),
    };
    loop {
        let batch = match accepted.take() {
            Some(batch) => batch,
            None => match run.respond().await? {
                Response::Finished(result) => return Ok(*result),
                Response::Retry => {
                    run.save(NextStep::CallModel).await?;
                    continue;
                },
                Response::Tools(batch) => {
                    run.save(batch.step()).await?;
                    *batch
                },
            },
        };
        run.execute(batch).await?;
        run.save(NextStep::CallModel).await?;
    }
}

fn destinations(turn: &Turn) -> Vec<Destination> {
    let providers = turn.destinations();
    providers
        .map(|provider| Destination::new(provider.as_ref()))
        .collect()
}

/// An accepted response whose tools have not run, and what may run them.
struct Batch {
    provider: Arc<dyn LlmProvider>,
    response: CompletionResponse,
    identity: ProviderIdentity,
    tools: RequestTools,
    offered: Offered,
    settled: Vec<SettledTool<'static>>,
}

impl Batch {
    fn step(&self) -> NextStep<'_> {
        NextStep::RunTools(PendingTools {
            response: Cow::Borrowed(&self.response),
            identity: Cow::Borrowed(&self.identity),
            offered: self.offered,
            vision: self.tools.vision,
            settled: Vec::new(),
        })
    }
}

enum Response {
    Finished(Box<AgentRunResult>),
    /// The conversation now asks the model to go on or to try again.
    Retry,
    Tools(Box<Batch>),
}

pub(super) struct Saver<'a> {
    pub recorder: &'a dyn RunRecorder,
    pub clock: Clock<'a>,
}

struct Run<'a> {
    turn: Turn,
    host: &'a dyn Host,
    scope: Option<&'a Scope<'a>>,
    stop: Stop<'a>,
    registry: Registry,
    chain: Chain<'a>,
    progress: Progress,
    omitted: OmittedImages,
    /// Children of a saved run whose host no longer delegates.
    children: Tally,
    saver: Option<Arc<Saver<'a>>>,
    /// Empty without a saver.
    transcript: Transcript,
}

impl<'a> Run<'a> {
    async fn start(
        mut turn: Turn,
        host: &'a dyn Host,
        scope: Option<&'a Scope<'a>>,
        stop: Stop<'a>,
        saver: Option<Arc<Saver<'a>>>,
        catalog: Option<(&ToolCatalog, ToolAudience)>,
        past: Past,
    ) -> Result<Self> {
        let mut registry = Registry::new(&mut turn, catalog)?;
        let mut chain = ChainState::new(&turn.limits);
        let mut progress = Progress::new(&turn.limits);
        let destinations = destinations(&turn);
        let (transcript, origins) = past.begin(&mut turn.messages, host, &destinations).await?;
        chain.origins = origins;
        progress.start = turn.messages.len();
        check_stop(&stop)?;
        registry
            .prepare(&turn, host, saver.as_ref().map(|saver| &saver.clock))
            .await?;
        let history = turn.messages.len().saturating_sub(1);
        let omitted = context::trim_images(&mut turn.messages, history)?;
        Ok(Self {
            turn,
            host,
            scope,
            registry,
            chain: Chain::new(stop.clone(), chain),
            stop,
            progress,
            omitted,
            children: Tally::default(),
            saver,
            transcript,
        })
    }

    async fn restore(
        mut turn: Turn,
        host: &'a dyn Host,
        scope: Option<&'a Scope<'a>>,
        stop: Stop<'a>,
        saver: Option<Arc<Saver<'a>>>,
        catalog: Option<(&ToolCatalog, ToolAudience)>,
        state: RunState<'_>,
    ) -> Result<(Self, Option<Batch>)> {
        if !turn.messages.is_empty() {
            return Err(StateError::MessagesSupplied.into());
        }
        // Only [RunState::from_step] puts a state and its log together.
        if state.messages.is_empty() {
            return Err(StateError::Inconsistent.into());
        }
        state.check_destinations(&turn)?;
        let RunState {
            version: _,
            next,
            active: _,
            limits,
            transcript,
            messages,
            owners,
            trimmed: _,
            omitted,
            progress,
            chain,
            tools,
            children,
            destinations,
            cooldowns,
        } = state;
        let mut registry = Registry::new(&mut turn, catalog)?;
        registry.restore(tools)?;
        turn.limits = limits.into_owned();
        turn.messages = messages.into_owned();
        let supplied = self::destinations(&turn);
        let same = |slot: usize| {
            supplied
                .get(slot)
                .is_some_and(|supplied| destinations.get(slot) == Some(supplied))
        };
        let now = host.now();
        for cooldown in cooldowns.iter().filter(|cooldown| same(cooldown.slot)) {
            turn.circuits
                .restore(supplied[cooldown.slot].clone(), now, cooldown);
        }
        let mut chain = chain.into_owned();
        chain.retain_prefix(same);
        let mut transcript = transcript.into_owned();
        if let Some(mut owners) = owners
            && supplied != owners.destinations()
        {
            transcript.supply(&supplied)?;
            owners.supply(supplied);
            let (slot, past) = (chain.origins.current(), chain.origins.past());
            chain.origins = owners.origins(slot, past);
        }
        check_stop(&stop)?;
        registry
            .prepare(&turn, host, saver.as_ref().map(|saver| &saver.clock))
            .await?;
        let run = Self {
            host,
            scope,
            registry,
            chain: Chain::new(stop.clone(), chain),
            stop,
            progress: progress.into_owned(),
            omitted: omitted.into_owned(),
            children,
            saver,
            transcript,
            turn,
        };
        let batch = match next {
            NextStep::CallModel => None,
            NextStep::RunTools(pending) => Some(run.reopen(pending)?),
        };
        Ok((run, batch))
    }

    /// Validate a saved batch against the tools supplied now.
    fn reopen(&self, pending: PendingTools<'_>) -> Result<Batch> {
        // The host may have turned on delegation since.
        if pending.calls().iter().any(|call| self.reserved(&call.id)) {
            return Err(StateError::Inconsistent.into());
        }
        if let Some(open) = pending
            .settled
            .iter()
            .find(|settled| settled.certainty() == Certainty::Uncertain)
        {
            return Err(StateError::UncertainCall {
                call_id: open.call.id.clone(),
            }
            .into());
        }
        let settled = pending
            .settled
            .into_iter()
            .map(|settled| SettledTool {
                version: settled.version,
                call: Cow::Owned(settled.call.into_owned()),
                reply: Cow::Owned(settled.reply.into_owned()),
                spent: settled.spent,
            })
            .collect();
        let slot = self.chain.state.origins.current();
        let provider = self
            .turn
            .destinations()
            .nth(slot)
            .ok_or(StateError::Inconsistent)?;
        let strip = pending.offered == Offered::Nothing;
        Ok(Batch {
            provider: Arc::clone(provider),
            tools: self
                .registry
                .request(&self.turn, provider.as_ref(), strip)?,
            response: pending.response.into_owned(),
            identity: pending.identity.into_owned(),
            offered: pending.offered,
            settled,
        })
    }

    fn reserved(&self, id: &str) -> bool {
        self.scope.is_some_and(|scope| scope.reserved(id))
    }

    /// Nothing without a recorder.
    fn log(&mut self) -> Result<()> {
        if self.saver.is_none() {
            return Ok(());
        }
        let state = &self.chain.state;
        self.transcript.update(&Conversation {
            messages: &self.turn.messages,
            origins: &state.origins,
            omitted: &self.omitted,
            last_image: self.progress.last_image,
            summary: state.compacted.as_ref(),
        })?;
        Ok(())
    }

    async fn save(&mut self, next: NextStep<'_>) -> Result<()> {
        self.log()?;
        let Some(saver) = &self.saver else {
            return Ok(());
        };
        let now = self.host.now();
        let destinations = destinations(&self.turn);
        let cooldowns = destinations
            .iter()
            .enumerate()
            .filter_map(|(slot, destination)| self.turn.circuits.save(slot, destination, now))
            .collect();
        let state = RunState {
            version: RunState::VERSION,
            next,
            active: saver.clock.active(),
            limits: Cow::Borrowed(&self.turn.limits),
            transcript: Cow::Borrowed(&self.transcript),
            messages: Cow::Borrowed(&self.turn.messages),
            owners: None,
            trimmed: self.omitted.positions(),
            omitted: Cow::Borrowed(&self.omitted),
            progress: Cow::Borrowed(&self.progress),
            chain: Cow::Borrowed(&self.chain.state),
            tools: self.registry.visible(),
            children: tally(self.scope, &self.children),
            destinations,
            cooldowns,
        };
        saver.recorder.record(&state).await?;
        self.transcript.saved();
        Ok(())
    }

    /// Request the model once and take its answer as far as the tools.
    async fn respond(&mut self) -> Result<Response> {
        let max_iterations = match self.turn.registry_mode {
            ToolRegistryMode::Full => self.turn.limits.max_iterations,
            ToolRegistryMode::Lazy => self.turn.limits.max_iterations.saturating_mul(3),
        };
        if self.progress.iteration >= max_iterations {
            return Err(Error::IterationLimit(max_iterations));
        }
        self.progress.iteration += 1;
        let iterations = self.progress.iteration;
        let Self {
            turn,
            host,
            scope,
            registry,
            chain,
            progress,
            ..
        } = self;
        host.event(RunnerEvent::Iteration(iterations));
        host.event(RunnerEvent::Thinking);
        let can_continue = progress.tool_calls > 0
            && progress.tool_calls >= turn.limits.auto_continue_min_tool_calls
            && progress.nudges < turn.limits.max_auto_continues
            && iterations < max_iterations;
        let strip = progress.detector.stage() == InterventionStage::StripTools;
        let reply = chain
            .request(
                turn,
                *host,
                registry,
                strip,
                can_continue || !progress.last_answer.is_empty(),
            )
            .await;
        host.event(RunnerEvent::ThinkingDone);
        let Reply {
            provider,
            mut response,
            identity,
            tools,
        } = reply?;
        chain.check_stop()?;
        let offered = if strip {
            progress.detector.clear_strip_tools();
            Offered::Nothing
        } else {
            Offered::Visible
        };
        if tools.text
            && response.tool_calls.is_empty()
            && let Some(text) = &response.text
        {
            let (mut calls, mut remaining) = parse_tool_calls_from_text(text);
            if calls.is_empty() {
                let (cleaned, recovered) = recover_tool_calls_from_content(text);
                if !recovered.is_empty() {
                    calls = recovered;
                    remaining = Some(cleaned);
                }
            }
            // Text-mode calls arrive as ordinary text on the wire. Apply
            // the same batch bound before approval or tool side effects.
            if calls.len() > crate::streaming::MAX_TOOL_CALLS {
                return Err(Error::Interrupted(ModelError::Protocol(
                    "too many text tool calls".into(),
                )));
            }
            // Text-mode IDs are generated locally. Avoid collisions with a
            // persisted call after a worker restart.
            for call in &mut calls {
                while turn.messages.iter().any(
                    |m| matches!(m,ChatMessage::Tool{tool_call_id,..} if tool_call_id==&call.id),
                ) {
                    call.id = crate::tool_parsing::new_synthetic_tool_call_id("text");
                }
            }
            response.text = remaining;
            response.tool_calls = calls;
        }
        moonkit_llm::normalize_tool_call_arguments_from_schemas(
            &mut response.tool_calls,
            &tools.schemas,
        );
        if iterations == 1
            && response.tool_calls.is_empty()
            && tools.find("exec").is_some()
            && let Some(ChatMessage::User {
                content: moonkit_llm::UserContent::Text(text),
                ..
            }) = turn.messages.last()
            && let Some(command) = explicit_shell_command(text)
        {
            response.tool_calls.push(moonkit_llm::ToolCall {
                id: crate::tool_parsing::new_synthetic_tool_call_id("forced"),
                name: "exec".into(),
                arguments: serde_json::json!({"command":command}),
                argument_diagnostic: None,
                metadata: None,
            });
        }
        host.after_llm_call(&identity, &response).await?;
        chain.check_stop()?;
        if tools.text
            && response.tool_calls.is_empty()
            && !progress.malformed_retried
            && looks_like_failed_tool_call(&response.text)
        {
            progress.malformed_retried = true;
            turn.messages.push(ChatMessage::from(&response));
            turn.messages
                .push(ChatMessage::user(MALFORMED_TOOL_RETRY_PROMPT));
            return Ok(Response::Retry);
        }
        if !progress.empty_name_retried
            && let Some(call) = find_empty_tool_name_call(&response.tool_calls)
            && !has_named_tool_call(&response.tool_calls)
        {
            progress.empty_name_retried = true;
            turn.messages
                .push(ChatMessage::user(empty_tool_name_retry_prompt(call)));
            return Ok(Response::Retry);
        }
        let mut text = clean_response(response.text.as_deref().unwrap_or_default());
        if response.tool_calls.is_empty() {
            if can_continue && !is_substantive_answer_text(&text) {
                progress.nudges += 1;
                host.event(RunnerEvent::AutoContinue {
                    iteration: iterations,
                    max_iterations,
                });
                if !text.is_empty() {
                    turn.messages.push(ChatMessage::from(&response));
                }
                turn.messages.push(ChatMessage::user(AUTO_CONTINUE_NUDGE));
                return Ok(Response::Retry);
            }
            if text.is_empty() {
                text.clone_from(&progress.last_answer);
            }
            if text.is_empty() {
                return Err(Error::Interrupted(ModelError::EmptyStream));
            }
            response.text = Some(text);
            let result = self.finish(response, identity).await?;
            return Ok(Response::Finished(Box::new(result)));
        }
        if response.tool_calls.iter().any(|c| {
            c.id.trim().is_empty()
                || scope.is_some_and(|s| s.reserved(&c.id))
                || !progress.seen.insert(c.id.clone())
        }) {
            return Err(ModelError::Protocol("missing or duplicate tool call id".into()).into());
        }
        if !text.is_empty() {
            progress.last_answer.clone_from(&text);
            host.event(RunnerEvent::ProgressText(
                response.text.clone().unwrap_or_default(),
            ));
        }
        progress.tool_calls += response.tool_calls.len();
        if scope.is_some_and(|s| s.over_budget(progress.tool_calls)) {
            return Err(Error::Blocked("Child tool limit reached".into()));
        }
        Ok(Response::Tools(Box::new(Batch {
            provider,
            response,
            identity,
            tools,
            offered,
            settled: Vec::new(),
        })))
    }

    async fn finish(
        &mut self,
        response: CompletionResponse,
        identity: ProviderIdentity,
    ) -> Result<AgentRunResult> {
        self.turn.messages.push(ChatMessage::from(&response));
        self.log()?;
        let text = response.text.unwrap_or_default();
        self.host.event(RunnerEvent::FinalText(text.clone()));
        let mut messages = std::mem::take(&mut self.turn.messages);
        std::mem::take(&mut self.omitted).restore(&mut messages);
        let chain = &self.chain.state;
        chain
            .origins
            .prepare(&mut messages, chain.origins.current());
        let result = AgentRunResult {
            text,
            messages,
            provider: identity,
            iterations: self.progress.iteration,
            tool_calls_made: self.progress.tool_calls,
            usage: chain
                .usage
                .saturating_add(&tally(self.scope, &self.children).usage),
            request_usage: response.usage,
        };
        self.host.agent_end(&result).await;
        // Nothing waits after this, so the result is certain to be returned.
        if let Some(saver) = &self.saver {
            saver.recorder.finished(&self.transcript);
        }
        Ok(result)
    }

    /// Run a whole batch, then steer. The next step is a model request.
    async fn execute(&mut self, batch: Batch) -> Result<()> {
        let Batch {
            provider,
            mut response,
            identity,
            tools,
            offered: _,
            settled,
        } = batch;
        let Self {
            turn,
            host,
            scope,
            stop,
            registry,
            chain,
            progress,
            omitted,
            children,
            saver,
            transcript: _,
        } = self;
        let parent = Parent {
            scope: *scope,
            turn,
            active: &provider,
            identity: &identity,
            children,
        };
        let replies = tools::batch(
            registry,
            &mut response.tool_calls,
            settled,
            &mut progress.detector,
            &tools::Control::new(*host, &tools, &parent, stop, saver.as_deref()),
        )
        .await?;
        chain.check_stop()?;
        let replaced = tools::append(
            &mut turn.messages,
            &mut chain.state.origins,
            &mut progress.last_image,
            &response,
            replies,
        );
        if replaced {
            chain.invalidate_prefix();
        }
        tools::intervene(&mut progress.detector, *host, &mut turn.messages);
        for guidance in host.steer().await {
            turn.messages.push(ChatMessage::user(guidance));
        }
        let mut snapshot = chain
            .state
            .origins
            .view(&turn.messages, chain.state.origins.current());
        omitted.restore_snapshot(&mut snapshot);
        host.checkpoint(&snapshot).await
    }
}
