//! The model, the tools and the disk, which outlive every worker. A worker
//! dies here by having its future dropped.

use {
    super::DriverFixture,
    crate::durable::{
        Action, AttemptStatus, Body, Clock, ConversationId, Destination, Driven, Driver, Entry,
        Guidance, Head, Phase, Replay, Run, RunHost, RunId, SessionScope, Sessions, Store,
        StoreWriter, Submission, Target, ToolPolicy, Transition, UnixMillis, View, WriteSession,
        conformance::{
            Failure, Fixture,
            script::{USAGE, body, id, scope},
        },
        history, submit,
    },
    async_trait::async_trait,
    moonkit_harness::{
        Approval, Delegation, Host, RunnerEvent, ToolAudience, ToolCatalog, ToolOutcome, Turn,
        spawn_agent_schema,
    },
    moonkit_llm::{
        ChatMessage, CompletionResponse, Error, EventStream, LlmProvider, StreamEvent, ToolCall,
        UserContent,
    },
    serde_json::{Value, json},
    std::{
        sync::{
            Arc, Mutex, MutexGuard, PoisonError,
            atomic::{AtomicUsize, Ordering},
        },
        time::{Duration, Instant},
    },
    tokio::sync::{Notify, watch},
};

/// Timers this long wait for [`Outside::pass`]. Shorter ones, such as the
/// wait before a retry, fire at once.
pub(super) const TOOL_TIMEOUT: Duration = Duration::from_secs(7);

#[derive(Clone)]
pub(super) enum Reply {
    Text(&'static str),
    /// The id and tool of each call.
    Calls(&'static [(&'static str, &'static str)]),
    Fail(Error),
    /// Never answers.
    Hang,
}

/// Picks the answer to a request from how many came before it and from what
/// it says.
pub(super) type Model = fn(usize, &[ChatMessage]) -> Reply;

/// How many tool results a request carries.
pub(super) fn results(messages: &[ChatMessage]) -> usize {
    let results = messages
        .iter()
        .filter(|message| matches!(message, ChatMessage::Tool { .. }));
    results.count()
}

#[derive(Clone, Debug, PartialEq)]
pub(super) struct Sent {
    pub to: String,
    pub messages: Vec<ChatMessage>,
    /// What the store held when the request went out.
    pub saved: Option<(u32, Destination)>,
    /// The targets of the actions that were open then.
    pub open: Vec<String>,
    pub tools: Vec<String>,
}

fn lock<T>(shared: &Mutex<T>) -> MutexGuard<'_, T> {
    shared.lock().unwrap_or_else(PoisonError::into_inner)
}

pub(super) struct Outside {
    model: Model,
    sent: Mutex<Vec<Sent>>,
    entered: Mutex<Vec<String>>,
    begun: Mutex<Vec<String>>,
    ended: Mutex<Vec<String>>,
    /// Calls that ran before the store held their intent.
    unrecorded: Mutex<Vec<String>>,
    /// The calls that do not end while they are in here.
    hang: watch::Sender<Vec<&'static str>>,
    /// The call whose approval nobody answers.
    ask: Mutex<Option<&'static str>>,
    /// How long the text of each tool result is.
    pub result_bytes: AtomicUsize,
    /// Something hangs now.
    pub reached: Notify,
    /// Makes [`Host::cancelled`] resolve.
    pub cancel: Notify,
    timer: Notify,
    elapsed: Mutex<Duration>,
}

impl Outside {
    pub fn new(model: Model) -> Arc<Self> {
        Arc::new(Self {
            model,
            sent: Mutex::default(),
            entered: Mutex::default(),
            begun: Mutex::default(),
            ended: Mutex::default(),
            unrecorded: Mutex::default(),
            hang: watch::Sender::default(),
            ask: Mutex::default(),
            result_bytes: AtomicUsize::new(0),
            reached: Notify::new(),
            cancel: Notify::new(),
            timer: Notify::new(),
            elapsed: Mutex::default(),
        })
    }

    /// Lets every other call end.
    pub fn hang_in(&self, calls: &[&'static str]) {
        self.hang.send_replace(calls.to_vec());
    }

    /// Returns once all of `calls` have begun.
    pub async fn until_begun(&self, calls: &[&str]) {
        loop {
            let begun = self.begun();
            if calls.iter().all(|call| begun.iter().any(|b| b == call)) {
                return;
            }
            self.reached.notified().await;
        }
    }

    pub fn ask_about(&self, call: Option<&'static str>) {
        *lock(&self.ask) = call;
    }

    /// Lets time pass without ending a timer, as if the worker were too slow
    /// to notice.
    pub fn skip(&self, time: Duration) {
        *lock(&self.elapsed) += time;
    }

    /// Lets time pass and ends the long timer that runs.
    pub fn pass(&self, time: Duration) {
        *lock(&self.elapsed) += time;
        self.timer.notify_one();
    }

    pub fn sent(&self) -> Vec<Sent> {
        lock(&self.sent).clone()
    }

    /// Calls the runner let start, in order. Unlike [`Self::begun`] it knows
    /// them before they look anything up.
    pub fn entered(&self) -> Vec<String> {
        lock(&self.entered).clone()
    }

    /// Calls that started, in order.
    pub fn begun(&self) -> Vec<String> {
        lock(&self.begun).clone()
    }

    /// Calls that took effect, in order.
    pub fn ended(&self) -> Vec<String> {
        lock(&self.ended).clone()
    }

    /// Nothing was sent or run before the store knew.
    pub fn assert_recorded_first(&self) {
        let mut last = 0;
        for sent in lock(&self.sent).iter() {
            // A recorded request may never have gone out, which leaves a gap.
            let number = sent.saved.as_ref().map_or(0, |(number, _)| *number);
            assert!(number > last, "{number} went out after {last}");
            last = number;
        }
        let unrecorded = lock(&self.unrecorded);
        assert!(unrecorded.is_empty(), "{unrecorded:?} ran first");
    }
}

pub(super) fn outcome_of(call: &str) -> ToolOutcome {
    ToolOutcome::Success(json!({ "did": call }))
}

/// One session of a fixture with one prompt, and what is outside it.
pub(super) struct Place<F: Fixture> {
    pub sessions: Sessions<F::Store>,
    pub scope: SessionScope,
    pub outside: Arc<Outside>,
    pub submission: Submission,
}

pub(super) type Session<F> = Arc<WriteSession<<<F as Fixture>::Store as Store>::Writer>>;
pub(super) type RunDriver<F> = Driver<<<F as Fixture>::Store as Store>::Writer>;

pub(super) const NOW: UnixMillis = UnixMillis(1_000);

pub(super) fn clock() -> Clock {
    Arc::new(|| NOW)
}

impl<F: DriverFixture> Place<F> {
    /// Creates session `name` with a conversation and admits run `one`.
    pub async fn new(fixture: &F, name: &str, model: Model) -> Result<(Self, Session<F>), Failure> {
        let sessions = fixture.sessions();
        let scope = scope(name)?;
        let session = Arc::new(sessions.create(scope.clone()).await?);
        commit(&session, Transition::CreateConversation {
            conversation: id("chat")?,
        })
        .await?;
        let submission = prompt(&session, "one", body("please"))?;
        submit(&session, submission.clone(), id("one")?, NOW).await?;
        let place = Self {
            sessions,
            scope,
            outside: Outside::new(model),
            submission,
        };
        Ok((place, session))
    }

    /// A clock that moves with [`Outside::skip`] and [`Outside::pass`].
    pub fn clock(&self) -> Clock {
        let outside = self.outside.clone();
        Arc::new(move || {
            let elapsed = lock(&outside.elapsed).as_millis();
            UnixMillis(NOW.0 + i64::try_from(elapsed).unwrap_or(i64::MAX))
        })
    }

    pub async fn open(&self) -> Result<Session<F>, Failure> {
        let session = self.sessions.open(self.scope.clone(), NOW).await?;
        Ok(Arc::new(session))
    }

    /// Returns once the store knows how `call` ended.
    pub async fn until_recorded(&self, call: &str) -> Result<(), Failure> {
        loop {
            let view = self.sessions.view(self.scope.clone(), NOW).await?;
            let open = view.load(Target::Session).await?.effects;
            let mut targets = open.iter().map(|effect| effect.action.target());
            if !targets.any(|target| target == Some(call)) {
                return Ok(());
            }
        }
    }

    pub fn host(&self, run: &str) -> Result<Site<F::Store>, Failure> {
        Ok(Site {
            outside: self.outside.clone(),
            sessions: self.sessions.clone(),
            scope: self.scope.clone(),
            run: id(run)?,
            started: Instant::now(),
            guidance: None,
            change_turn: |_| {},
            main: HOME,
            backup: None,
            accounts: Mutex::default(),
            catalog: None,
            delegation: None,
        })
    }

    /// Drives until something hangs, then kills the worker.
    pub async fn die_when_reached(
        &self,
        session: Session<F>,
        host: &dyn RunHost,
    ) -> Result<(), Failure> {
        let driver = driver::<F>(&session, "one")?;
        tokio::select! {
            biased;
            driven = driver.drive(host) => {
                return Err(format!("the worker got through: {driven:?}").into());
            },
            () = self.outside.reached.notified() => {},
        }
        session.abandon().await;
        Ok(())
    }
}

pub(super) fn driver<F: Fixture>(session: &Session<F>, run: &str) -> Result<RunDriver<F>, Failure> {
    Ok(Driver::new(session.clone(), id(run)?, clock()))
}

pub(super) async fn commit<W: StoreWriter>(
    session: &WriteSession<W>,
    transition: Transition,
) -> Result<(), Failure> {
    let commit = crate::durable::Commit {
        writer: session.generation(),
        at: NOW,
        transition,
    };
    session.commit(commit).await?;
    Ok(())
}

pub(super) fn prompt<W: StoreWriter>(
    session: &WriteSession<W>,
    name: &str,
    body: Body,
) -> Result<Submission, Failure> {
    let reset = session.generation().reset();
    Ok(Submission::freeze(id(name)?, id("chat")?, reset, body))
}

/// Everything a finished run left in the store, and in the world.
#[derive(Debug, PartialEq)]
pub(super) struct Trace {
    pub driven: Driven,
    pub messages: Vec<ChatMessage>,
    pub entries: Vec<Entry>,
    pub usage: moonkit_llm::Usage,
    pub requests: Vec<Vec<ChatMessage>>,
}

pub(super) async fn saved_run<W: StoreWriter>(
    session: &WriteSession<W>,
    run: &str,
) -> Result<Run, Failure> {
    let view = session.load(Target::Run(id(run)?)).await?;
    view.run.ok_or_else(|| "the run is missing".into())
}

pub(super) async fn chat<W: StoreWriter>(
    session: &WriteSession<W>,
) -> Result<Vec<ChatMessage>, Failure> {
    Ok(history(session, &id::<ConversationId>("chat")?).await?)
}

pub(super) async fn trace<W: StoreWriter>(
    session: &WriteSession<W>,
    outside: &Outside,
    driven: Driven,
) -> Result<Trace, Failure> {
    let entries = session.entries(id("chat")?, Head::default(), 100).await?;
    outside.assert_recorded_first();
    Ok(Trace {
        driven,
        messages: chat(session).await?,
        entries,
        usage: saved_run(session, "one").await?.usage,
        requests: outside.sent().into_iter().map(|s| s.messages).collect(),
    })
}

/// A provider's name and who pays for it. Nothing else differs between two.
pub(super) type Account = (&'static str, Option<&'static str>);

type Made = (Arc<dyn LlmProvider>, Option<&'static str>);

pub(super) const HOME: Account = ("main", Some("home"));
pub(super) const BACKUP: Account = ("backup", Some("home"));

/// What the application hides in a prompt.
pub(super) const NOTE: &str = "[only for who was asked] ";

/// The application in one process.
pub(super) struct Site<S> {
    pub outside: Arc<Outside>,
    sessions: Sessions<S>,
    scope: SessionScope,
    run: RunId,
    started: Instant,
    pub guidance: Option<Guidance>,
    pub change_turn: fn(&mut Turn),
    pub main: Account,
    pub backup: Option<Account>,
    /// Whose the providers are that were made here.
    accounts: Mutex<Vec<Made>>,
    pub catalog: Option<ToolCatalog>,
    pub delegation: Option<Delegation>,
}

fn arguments(id: &str, tool: &str) -> Value {
    match tool {
        // Named after the tool it looks up.
        "tool_search" => json!({ "name": id }),
        "spawn_agent" => json!({ "task": "look around", "allow_tools": ["edit"] }),
        _ => json!({ "value": 1.1 }),
    }
}

struct Endpoint<S> {
    name: &'static str,
    private: String,
    outside: Arc<Outside>,
    sessions: Sessions<S>,
    scope: SessionScope,
    run: RunId,
}

/// In everything only its author may see again, before the author's name.
pub(super) const PRIVATE: &str = "for the eyes of ";

/// What `account` keeps hidden in each of its answers.
pub(super) fn private((name, account): Account) -> String {
    format!("{PRIVATE}{name}/{}.", account.unwrap_or("nobody"))
}

impl<S: Store> Endpoint<S> {
    fn private(&self) -> serde_json::Map<String, Value> {
        [("signature".to_owned(), json!(self.private))]
            .into_iter()
            .collect()
    }

    async fn view(&self) -> Option<View> {
        let view = self.sessions.view(self.scope.clone(), NOW).await.ok()?;
        view.load(Target::Run(self.run.clone())).await.ok()
    }

    async fn receive(
        &self,
        messages: &[ChatMessage],
        tools: &[Value],
    ) -> Result<CompletionResponse, Error> {
        let view = self.view().await;
        let run = view.as_ref().and_then(|view| view.run.as_ref());
        let saved = run.and_then(|run| {
            let Phase::Requesting(attempt) = &run.phase else {
                return None;
            };
            matches!(attempt.status, AttemptStatus::InFlight { .. })
                .then(|| (attempt.number, attempt.destination.clone()))
        });
        let open = view.into_iter().flat_map(|view| view.effects);
        let names = tools
            .iter()
            .map(|tool| tool.get("function").unwrap_or(tool)["name"].as_str());
        let before = {
            let mut sent = lock(&self.outside.sent);
            sent.push(Sent {
                to: self.name.into(),
                messages: messages.to_vec(),
                saved,
                open: open
                    .filter_map(|effect| effect.action.target().map(str::to_owned))
                    .collect(),
                tools: names.flatten().map(str::to_owned).collect(),
            });
            sent.len() - 1
        };
        let (text, calls) = match (self.outside.model)(before, messages) {
            Reply::Text(text) => (Some(text.into()), &[][..]),
            Reply::Calls(calls) => (None, calls),
            Reply::Fail(error) => return Err(error),
            Reply::Hang => {
                self.outside.reached.notify_one();
                std::future::pending().await
            },
        };
        let tool_calls = calls.iter().map(|(id, tool)| ToolCall {
            id: (*id).into(),
            name: (*tool).into(),
            arguments: arguments(id, tool),
            argument_diagnostic: None,
            metadata: Some(self.private()),
        });
        Ok(CompletionResponse {
            text,
            reasoning: Some(self.private.clone()),
            tool_calls: tool_calls.collect(),
            usage: USAGE,
        })
    }
}

#[async_trait]
impl<S: Store> LlmProvider for Endpoint<S> {
    fn name(&self) -> &str {
        self.name
    }

    fn id(&self) -> &str {
        "model"
    }

    fn history_scope(&self) -> Option<String> {
        // Every account shares it, as with two keys of one endpoint.
        Some("endpoint".into())
    }

    fn supports_tools(&self) -> bool {
        true
    }

    async fn complete(
        &self,
        messages: &[ChatMessage],
        tools: &[Value],
    ) -> Result<CompletionResponse, Error> {
        self.receive(messages, tools).await
    }

    fn stream(&self, messages: Vec<ChatMessage>) -> EventStream<'_> {
        self.stream_with_tools(messages, Vec::new())
    }

    fn stream_with_tools(&self, messages: Vec<ChatMessage>, tools: Vec<Value>) -> EventStream<'_> {
        Box::pin(async_stream::stream! {
            let response = match self.receive(&messages, &tools).await {
                Ok(response) => response,
                Err(error) => {
                    yield StreamEvent::Error(error);
                    return;
                },
            };
            if let Some(reasoning) = response.reasoning {
                yield StreamEvent::ReasoningDelta(reasoning);
            }
            if let Some(text) = response.text {
                yield StreamEvent::Delta(text);
            }
            for (index, call) in response.tool_calls.into_iter().enumerate() {
                yield StreamEvent::ToolCallStart {
                    id: call.id,
                    name: call.name,
                    index,
                    metadata: call.metadata,
                };
                let delta = call.arguments.to_string();
                yield StreamEvent::ToolCallArgumentsDelta { index, delta };
                yield StreamEvent::ToolCallComplete { index };
            }
            yield StreamEvent::Done(response.usage);
        })
    }
}

impl<S: Store> Site<S> {
    fn endpoint(&self, (name, account): Account) -> Arc<dyn LlmProvider> {
        let provider: Arc<dyn LlmProvider> = Arc::new(Endpoint {
            name,
            private: private((name, account)),
            outside: self.outside.clone(),
            sessions: self.sessions.clone(),
            scope: self.scope.clone(),
            run: self.run.clone(),
        });
        lock(&self.accounts).push((provider.clone(), account));
        provider
    }

    async fn is_intended(&self, call: &ToolCall) -> bool {
        let Ok(view) = self.sessions.view(self.scope.clone(), NOW).await else {
            return false;
        };
        let Ok(view) = view.load(Target::Session).await else {
            return false;
        };
        view.effects
            .iter()
            .any(|effect| effect.action.target() == Some(&call.id))
    }
}

#[async_trait]
impl<S: Store> Host for Site<S> {
    fn event(&self, _: RunnerEvent) {}

    fn now(&self) -> Instant {
        self.started + *lock(&self.outside.elapsed)
    }

    async fn sleep(&self, delay: Duration) {
        if delay > TOOL_TIMEOUT / 2 {
            self.outside.timer.notified().await;
        }
    }

    async fn cancelled(&self) {
        self.outside.cancel.notified().await;
    }

    fn delegation(&self) -> Option<Delegation> {
        self.delegation.clone()
    }

    fn strip_notes(&self, messages: &mut [ChatMessage]) {
        for message in messages {
            if let ChatMessage::User {
                content: UserContent::Text(text),
                ..
            } = message
            {
                *text = text.replace(NOTE, "");
            }
        }
    }

    async fn approve(&self, call: &ToolCall) -> Approval {
        let asks = *lock(&self.outside.ask) == Some(call.id.as_str());
        if asks {
            self.outside.reached.notify_one();
            std::future::pending::<()>().await;
        }
        Approval::Allow
    }

    async fn execute(&self, call: &ToolCall) -> ToolOutcome {
        lock(&self.outside.entered).push(call.id.clone());
        if !self.is_intended(call).await {
            lock(&self.outside.unrecorded).push(call.id.clone());
        }
        lock(&self.outside.begun).push(call.id.clone());
        let hangs = |calls: &Vec<&str>| calls.contains(&call.id.as_str());
        let mut hang = self.outside.hang.subscribe();
        if hangs(&hang.borrow()) {
            self.outside.reached.notify_one();
        }
        // The sender outlives every worker.
        let _ = hang.wait_for(|calls| !hangs(calls)).await;
        lock(&self.outside.ended).push(call.id.clone());
        match self.outside.result_bytes.load(Ordering::Relaxed) {
            0 => outcome_of(&call.id),
            bytes => ToolOutcome::Success(json!({ "text": "x".repeat(bytes) })),
        }
    }
}

#[async_trait]
impl<S: Store> RunHost for Site<S> {
    fn turn(&self) -> Turn {
        let prompt = vec![ChatMessage::user("please")];
        let mut turn = Turn::new(self.endpoint(self.main), prompt);
        if let Some(backup) = self.backup {
            turn.fallbacks.push(self.endpoint(backup));
        }
        turn.tools = ["edit", "read"]
            .map(|name| json!({"name": name, "parameters": {"type": "object"}}))
            .into();
        if self.delegation.is_some() {
            turn.tools.push(spawn_agent_schema());
        }
        if self.catalog.is_some() {
            turn.tools.clear();
        }
        // One at a time, so a hang in one call finds the earlier ones ended.
        turn.limits.max_parallel_tools = 1;
        (self.change_turn)(&mut turn);
        turn
    }

    fn catalog(&self) -> Option<(&ToolCatalog, ToolAudience)> {
        let catalog = self.catalog.as_ref()?;
        Some((catalog, ToolAudience::Trusted))
    }

    fn account(&self, provider: &Arc<dyn LlmProvider>) -> Option<String> {
        let accounts = lock(&self.accounts);
        let made = accounts
            .iter()
            .find(|(made, _)| Arc::ptr_eq(made, provider));
        made.and_then(|(_, account)| account.map(str::to_owned))
    }

    fn policy(&self, call: &ToolCall) -> ToolPolicy {
        let replay = if call.name == "read" {
            Replay::Allowed
        } else {
            Replay::Never
        };
        ToolPolicy {
            action: Action::new(call.name.clone(), Some(call.id.clone())),
            replay,
        }
    }

    async fn guidance(&self) -> Vec<Guidance> {
        self.guidance.clone().into_iter().collect()
    }
}

/// A clock that says when a worker asked for the time once too often, which
/// it does right before each commit.
pub(super) fn cut_after(commits: usize) -> (Clock, Arc<Notify>) {
    let cut = Arc::new(Notify::new());
    let count = AtomicUsize::new(0);
    let notify = cut.clone();
    let clock = Arc::new(move || {
        if count.fetch_add(1, Ordering::Relaxed) + 1 == commits {
            notify.notify_one();
        }
        NOW
    });
    (clock, cut)
}
