//! Stop at every boundary, keep only bytes, and continue with new objects.
//! Every request, execution, later state and result must equal those of a
//! run that was never interrupted.
use {
    super::{log::Saved, *},
    moonkit_harness::{
        AgentRunResult, Delegation, NextStep, RunRecorder, RunState, StateError, ToolAudience,
        ToolCatalog, Transcript, TranscriptRecord, resume, resume_lazy, run_lazy,
        spawn_agent_schema,
    },
    moonkit_llm::{ContentPart, ToolCallArgumentSource},
    std::time::Instant,
};

#[path = "conversation.rs"]
mod conversation;
#[path = "refusal.rs"]
mod refusal;
#[path = "transcript.rs"]
mod transcript;

/// A host whose clock moves one second per tool, and by each retry delay.
struct Station {
    events: Mutex<Vec<RunnerEvent>>,
    clock: Mutex<Instant>,
    sleeps: Mutex<Vec<Duration>>,
    executions: Mutex<Vec<ToolCall>>,
    approvals: Mutex<usize>,
    starts: Mutex<usize>,
    steer: Mutex<VecDeque<Vec<String>>>,
    states: Mutex<Vec<Saved>>,
    /// The log that [Self::states] were saved with, and the last of them.
    saved: Mutex<Saved>,
    shown: Mutex<Option<Vec<ChatMessage>>>,
    stop_at: Option<usize>,
    /// As handed over with the answer, without going through bytes.
    ended: Mutex<Option<Transcript>>,
    deny: bool,
    prologue: fn(&mut Vec<ChatMessage>),
    delegation: Option<Delegation>,
}

impl Station {
    fn new(case: &Case, steer: VecDeque<Vec<String>>, stop_at: Option<usize>) -> Self {
        Self {
            events: Mutex::default(),
            clock: Mutex::new(Instant::now()),
            sleeps: Mutex::default(),
            executions: Mutex::default(),
            approvals: Mutex::default(),
            starts: Mutex::default(),
            steer: Mutex::new(steer),
            states: Mutex::default(),
            saved: Mutex::default(),
            shown: Mutex::default(),
            stop_at,
            ended: Mutex::default(),
            deny: false,
            prologue: system_first,
            delegation: case.delegation.clone(),
        }
    }

    fn finished(&self) -> usize {
        let events = self.events.lock().unwrap();
        events
            .iter()
            .filter(|event| matches!(event, RunnerEvent::Finished(_)))
            .count()
    }
}

#[async_trait]
impl RunRecorder for Station {
    async fn record(&self, state: &RunState<'_>) -> Result<()> {
        let mut states = self.states.lock().unwrap();
        let mut saved = self.saved.lock().unwrap();
        saved.store(state)?;
        if matches!(state.next_step(), NextStep::RunTools(_)) && !states.is_empty() {
            let summary = |record: &TranscriptRecord| record.bytes().starts_with(b"{\"Summary\"");
            assert!(state.transcript().changes().iter().all(summary));
        }
        // What the log reads as needs no copy of its own.
        if let Some(shown) = self.shown.lock().unwrap().take() {
            assert_eq!(state.transcript().history(&saved.log)?, shown);
        }
        // Large logs have their own test.
        if saved.log.iter().all(|bytes| bytes.len() < 100_000) {
            reads_back_whole(&saved);
        }
        states.push(saved.clone());
        if self.stop_at == Some(states.len() - 1) {
            return Err(Error::Blocked("worker stopped".into()));
        }
        Ok(())
    }

    fn finished(&self, transcript: &Transcript) {
        let mut saved = self.saved.lock().unwrap();
        saved.append(transcript);
        *self.ended.lock().unwrap() = Some(transcript.clone());
        *self.shown.lock().unwrap() = Some(transcript.history(&saved.log).unwrap());
    }
}

#[async_trait]
impl Host for Station {
    fn event(&self, event: RunnerEvent) {
        self.events.lock().unwrap().push(event);
    }

    fn now(&self) -> Instant {
        *self.clock.lock().unwrap()
    }

    async fn sleep(&self, delay: Duration) {
        self.sleeps.lock().unwrap().push(delay);
        // Retry delays in these scripts are shorter than any deadline.
        if delay >= Duration::from_secs(5) {
            std::future::pending().await
        }
        *self.clock.lock().unwrap() += delay;
    }

    fn run_recorder(&self) -> Option<&dyn RunRecorder> {
        Some(self)
    }

    fn delegation(&self) -> Option<Delegation> {
        self.delegation.clone()
    }

    async fn before_agent_start(&self, messages: &mut Vec<ChatMessage>) -> Result<()> {
        *self.starts.lock().unwrap() += 1;
        (self.prologue)(messages);
        Ok(())
    }

    fn strip_notes(&self, messages: &mut [ChatMessage]) {
        for message in messages {
            if let ChatMessage::User {
                content: moonkit_llm::UserContent::Text(text),
                ..
            } = message
            {
                *text = text.replace("[note]", "");
            }
        }
    }

    async fn approve(&self, _: &ToolCall) -> Approval {
        *self.approvals.lock().unwrap() += 1;
        if self.deny {
            return Approval::Deny("revoked".into());
        }
        Approval::Allow
    }

    async fn execute(&self, call: &ToolCall) -> ToolOutcome {
        self.executions.lock().unwrap().push(call.clone());
        *self.clock.lock().unwrap() += Duration::from_secs(1);
        if call.id.starts_with("image") {
            return ToolOutcome::Image {
                media_type: "image/png".into(),
                data: call.id.clone(),
            };
        }
        if call.id.starts_with("fail") {
            return ToolOutcome::Failure("no such file".into());
        }
        ToolOutcome::Success(call.arguments.clone())
    }

    async fn checkpoint(&self, messages: &[ChatMessage]) -> Result<()> {
        *self.shown.lock().unwrap() = Some(messages.to_vec());
        Ok(())
    }

    async fn steer(&self) -> Vec<String> {
        self.steer.lock().unwrap().pop_front().unwrap_or_default()
    }

    async fn compact(&self, _: &[ChatMessage], _: u32) -> Result<Option<Vec<ChatMessage>>> {
        Ok(Some(vec![ChatMessage::user("summary so far")]))
    }
}

fn system_first(messages: &mut Vec<ChatMessage>) {
    if matches!(messages.first(), Some(ChatMessage::System { .. })) {
        messages.remove(0);
    }
    messages.insert(0, ChatMessage::system("from the host"));
}

struct Case {
    provider: &'static str,
    replies: Vec<Vec<E>>,
    backup: Vec<Vec<E>>,
    steer: Vec<Vec<String>>,
    setup: fn(&mut Turn),
    catalog: Option<ToolCatalog>,
    delegation: Option<Delegation>,
}

impl Default for Case {
    fn default() -> Self {
        Self {
            provider: "a",
            replies: Vec::new(),
            backup: Vec::new(),
            steer: Vec::new(),
            setup: |_| {},
            catalog: None,
            delegation: None,
        }
    }
}

/// A state read back has lost nothing if it writes the same again.
fn reads_back_whole(saved: &Saved) {
    let state = saved.load().unwrap();
    assert_eq!(state.to_step().unwrap(), saved.step);
    assert!(state.transcript().changes().is_empty());
}

type Answer = std::result::Result<Value, String>;

#[derive(Debug, PartialEq)]
struct Trace {
    answer: Answer,
    requests: Vec<Request>,
    backup: Vec<Request>,
    executions: Vec<ToolCall>,
    states: Vec<Value>,
    log: Vec<Arc<[u8]>>,
    starts: usize,
}

fn answer_of(result: Result<AgentRunResult>) -> Answer {
    let result = result.map_err(|error| format!("{error:?}"))?;
    Ok(json!({
        "text": result.text, "messages": result.messages, "provider": result.provider,
        "iterations": result.iterations, "tools": result.tool_calls_made,
        "usage": result.usage, "request": result.request_usage,
    }))
}

/// Everything one process holds. Only replies nobody asked for, guidance
/// nobody read and bytes outlive it.
struct Process {
    primary: Arc<Script>,
    backup: Arc<Script>,
    host: Station,
}

impl Process {
    fn new(
        case: &Case,
        replies: VecDeque<Vec<E>>,
        backup: VecDeque<Vec<E>>,
        steer: VecDeque<Vec<String>>,
        stop_at: Option<usize>,
    ) -> Self {
        Self {
            primary: Script::new(case.provider, replies),
            backup: Script::new("backup", backup),
            host: Station::new(case, steer, stop_at),
        }
    }

    fn first(case: &Case, stop_at: Option<usize>) -> Self {
        Self::new(
            case,
            case.replies.clone().into(),
            case.backup.clone().into(),
            case.steer.clone().into(),
            stop_at,
        )
    }

    /// The process that takes over once this one is gone.
    fn successor(self, case: &Case) -> Self {
        let rest = |script: &Script| std::mem::take(&mut *script.replies.lock().unwrap());
        let steer = std::mem::take(&mut *self.host.steer.lock().unwrap());
        Self::new(case, rest(&self.primary), rest(&self.backup), steer, None)
    }

    fn turn(&self, case: &Case) -> Turn {
        let mut turn = turn(&self.primary);
        turn.fallbacks.push(self.backup.clone());
        if case.catalog.is_some() {
            turn.tools.clear();
        }
        (case.setup)(&mut turn);
        turn
    }

    async fn run(&self, case: &Case) -> Result<AgentRunResult> {
        let turn = self.turn(case);
        match &case.catalog {
            Some(catalog) => run_lazy(turn, &self.host, catalog, ToolAudience::Trusted).await,
            None => run(turn, &self.host).await,
        }
    }

    async fn resume(&self, case: &Case, saved: &Saved) -> Result<AgentRunResult> {
        let mut turn = self.turn(case);
        turn.messages.clear();
        // The saved limits must win.
        turn.limits = moonkit_harness::AgentLoopLimits::default();
        let state = saved.load()?;
        *self.host.saved.lock().unwrap() = saved.clone();
        match &case.catalog {
            Some(catalog) => {
                resume_lazy(turn, &self.host, catalog, ToolAudience::Trusted, state).await
            },
            None => resume(turn, &self.host, state).await,
        }
    }

    fn trace(&self, result: Result<AgentRunResult>) -> Trace {
        assert_eq!(self.host.finished(), 1);
        if let Ok(result) = &result {
            let shown = self.host.shown.lock().unwrap().take();
            assert_eq!(shown.as_ref(), Some(&result.messages));
        }
        let states = self.host.states.lock().unwrap();
        Trace {
            answer: answer_of(result),
            requests: self.primary.requests.lock().unwrap().clone(),
            backup: self.backup.requests.lock().unwrap().clone(),
            executions: self.host.executions.lock().unwrap().clone(),
            states: states.iter().map(Saved::json).collect(),
            log: self.host.saved.lock().unwrap().log.clone(),
            starts: *self.host.starts.lock().unwrap(),
        }
    }
}

/// Returns the uninterrupted run, so a test can check it did what it claims.
async fn survives_every_boundary(case: Case) -> Trace {
    let whole = Process::first(&case, None);
    let result = whole.run(&case).await;
    let whole = whole.trace(result);
    assert!(!whole.states.is_empty());
    assert_eq!(whole.starts, 1);
    for stop in 0..whole.states.len() {
        let first = Process::first(&case, Some(stop));
        let error = first.run(&case).await.unwrap_err();
        assert!(matches!(error, Error::Blocked(_)), "{error:?}");
        let mut joined = first.trace(Err(error));
        assert_eq!(joined.states, whole.states[..=stop], "before stop {stop}");
        let saved = first.host.states.lock().unwrap().pop().unwrap();
        let second = first.successor(&case);

        let result = second.resume(&case, &saved).await;
        let rest = second.trace(result);
        joined.answer = rest.answer;
        joined.requests.extend(rest.requests);
        joined.backup.extend(rest.backup);
        joined.executions.extend(rest.executions);
        joined.states.extend(rest.states);
        joined.log = rest.log;
        joined.starts += rest.starts;
        assert_eq!(joined, whole, "stopped at {stop}");
    }
    whole
}

fn text(text: &str) -> Vec<E> {
    vec![E::Delta(text.into()), done()]
}

fn one(id: &str, name: &str, args: &str) -> Vec<E> {
    let mut events = call(0, id, name, args);
    events.push(done());
    events
}

fn messages(trace: &Trace) -> Vec<ChatMessage> {
    serde_json::from_value(trace.answer.as_ref().unwrap()["messages"].clone()).unwrap()
}

fn user_texts(messages: &[ChatMessage]) -> Vec<&str> {
    messages
        .iter()
        .filter_map(|message| match message {
            ChatMessage::User {
                content: moonkit_llm::UserContent::Text(text),
                ..
            } => Some(text.as_str()),
            ChatMessage::System { .. }
            | ChatMessage::User { .. }
            | ChatMessage::Assistant { .. }
            | ChatMessage::Tool { .. } => None,
        })
        .collect()
}

#[tokio::test]
async fn batches_steering_usage_and_private_metadata() {
    let mut parallel = vec![E::ReasoningDelta("private thought".into())];
    parallel.extend([
        E::ToolCallStart {
            id: "signed".into(),
            name: "double".into(),
            metadata: json!({"thought_signature":"opaque"}).as_object().cloned(),
            index: 0,
        },
        E::ToolCallArgumentsDelta {
            index: 0,
            delta: r#"{"value":1}"#.into(),
        },
        E::ToolCallComplete { index: 0 },
    ]);
    parallel.extend(call(1, "second", "functions_double_1", r#"{"value":"2",}"#));
    parallel.push(done());
    let trace = survives_every_boundary(Case {
        replies: vec![parallel, invoke("third"), text("done")],
        steer: vec![vec!["be brief".into()], vec![]],
        ..Case::default()
    })
    .await;
    assert_eq!(trace.states.len(), 4);
    let answer = trace.answer.as_ref().unwrap();
    assert_eq!(answer["usage"]["input_tokens"], 15);
    assert_eq!(answer["iterations"], 3);
    let history = messages(&trace);
    assert_eq!(user_texts(&history), ["double 21", "be brief"]);
    assert!(
        matches!(&history[2], ChatMessage::Assistant { tool_calls, reasoning, .. }
        if reasoning.as_deref() == Some("private thought")
            && tool_calls[0].metadata.is_some()
            && tool_calls[1].argument_diagnostic.as_ref().unwrap().source
                == ToolCallArgumentSource::RepairedString)
    );
}

#[tokio::test]
async fn numbers_in_arguments_survive_exactly() {
    // The default parser reads the shortest form of some of these back as
    // a neighbouring number.
    let values = (1..400_u32)
        .map(|n| f64::from(n) * 1.234_567_890_123e-9 / 7.0)
        .collect::<Vec<_>>();
    let args = json!({ "value": values }).to_string();
    let trace = survives_every_boundary(Case {
        replies: vec![one("float", "double", &args), answer()],
        setup: |turn| {
            turn.tools[0]["parameters"] =
                json!({"type":"object","properties":{"value":{"type":"array"}}});
        },
        ..Case::default()
    })
    .await;
    assert_eq!(trace.executions.len(), 1);
}

#[tokio::test]
async fn lazy_activation_stays_visible() {
    let mut catalog = ToolCatalog::default();
    for name in ["double", "unused"] {
        catalog
            .register_public(json!({"name":name,"parameters":{"type":"object","properties":{"value":{"type":"integer"}}}}))
            .unwrap();
    }
    let trace = survives_every_boundary(Case {
        replies: vec![
            one("find", "tool_search", r#"{"query":"double"}"#),
            one("show", "tool_search", r#"{"name":"double"}"#),
            invoke("use"),
            text("done"),
        ],
        // Lazy discovery allows three times as many.
        setup: |turn| turn.limits.max_iterations = 2,
        catalog: Some(catalog),
        ..Case::default()
    })
    .await;
    let tools: Vec<_> = trace
        .requests
        .iter()
        .map(|(_, tools)| tools.len())
        .collect();
    assert_eq!(tools, [1, 1, 2, 2]);
    assert_eq!(trace.executions.len(), 1);
    assert!(trace.answer.is_ok());
}

#[tokio::test]
async fn nudges_keep_their_budget_and_the_last_answer() {
    let mut first = vec![E::Delta("A first finding.".into())];
    first.extend(invoke("call"));
    let trace = survives_every_boundary(Case {
        replies: vec![first, text("hm"), text(""), text("")],
        setup: |turn| turn.limits.auto_continue_min_tool_calls = 1,
        ..Case::default()
    })
    .await;
    // The two retries are boundaries too. Those responses were paid for.
    assert_eq!(trace.states.len(), 4);
    assert_eq!(trace.requests.len(), 4);
    assert_eq!(trace.answer.as_ref().unwrap()["text"], "A first finding.");
}

#[tokio::test]
async fn one_time_retries_are_not_granted_again() {
    let broken = "```tool_call\n{\"tool\": \"double\", \"arguments\": {\n```";
    let trace = survives_every_boundary(Case {
        replies: vec![text(broken), text(broken)],
        setup: |turn| turn.tool_mode = ToolMode::Text,
        ..Case::default()
    })
    .await;
    assert_eq!(trace.requests.len(), 2);
    assert_eq!(trace.states.len(), 1);

    let trace = survives_every_boundary(Case {
        replies: vec![
            one("blank", "", r#"{"value":1}"#),
            one("again", "", r#"{"value":1}"#),
            answer(),
        ],
        ..Case::default()
    })
    .await;
    // The second one is rejected like any other unknown tool.
    assert_eq!(trace.requests.len(), 3);
    assert_eq!(trace.states.len(), 3);
}

#[tokio::test]
async fn loop_detector_reaches_the_strip_and_withholds_tools_from_its_answer() {
    let trace = survives_every_boundary(Case {
        replies: vec![
            invoke("fail1"),
            invoke("fail2"),
            invoke("fail3"),
            // Called even though no tool was offered.
            invoke("fail4"),
            invoke("fine"),
            text("done"),
        ],
        ..Case::default()
    })
    .await;
    let tools: Vec<_> = trace
        .requests
        .iter()
        .map(|(_, tools)| tools.len())
        .collect();
    assert_eq!(tools, [1, 1, 1, 0, 1, 1]);
    let ran: Vec<_> = trace.executions.iter().map(|call| &*call.id).collect();
    assert_eq!(ran, ["fail1", "fail2", "fail3", "fine"]);
}

#[tokio::test]
async fn images_are_replaced_once_and_omitted_ones_return() {
    let trace = survives_every_boundary(Case {
        provider: "vision",
        replies: vec![invoke("image1"), invoke("image2"), answer()],
        setup: |turn| {
            let image = |data: String| ContentPart::Image {
                media_type: "image/png".into(),
                data,
            };
            // Just too large to send.
            let old = image("x".repeat(8 * 1024 * 1024));
            let prompt = (0..14).map(|n| image(n.to_string())).collect();
            turn.messages = vec![
                ChatMessage::user_multimodal(vec![old]),
                ChatMessage::user_multimodal(prompt),
            ];
        },
        ..Case::default()
    })
    .await;
    let images = |messages: &[ChatMessage]| {
        messages
            .iter()
            .map(|message| match message {
                ChatMessage::User {
                    content: moonkit_llm::UserContent::Multimodal(parts),
                    ..
                } => parts
                    .iter()
                    .filter(|part| matches!(part, ContentPart::Image { .. }))
                    .count(),
                ChatMessage::System { .. }
                | ChatMessage::User { .. }
                | ChatMessage::Assistant { .. }
                | ChatMessage::Tool { .. } => 0,
            })
            .sum::<usize>()
    };
    let sent: Vec<_> = trace
        .requests
        .iter()
        .map(|(sent, _)| images(sent))
        .collect();
    assert_eq!(sent, [14, 15, 15]);
    assert_eq!(images(&messages(&trace)), 16);
}

#[tokio::test]
async fn iteration_limit_and_duplicate_ids_still_apply() {
    let trace = survives_every_boundary(Case {
        replies: vec![invoke("one"), invoke("two")],
        setup: |turn| turn.limits.max_iterations = 2,
        ..Case::default()
    })
    .await;
    assert_eq!(trace.states.len(), 4);
    assert_eq!(trace.answer.unwrap_err(), "IterationLimit(2)");

    let trace = survives_every_boundary(Case {
        replies: vec![invoke("same"), invoke("other"), invoke("same")],
        ..Case::default()
    })
    .await;
    assert_eq!(trace.executions.len(), 2);
    assert!(trace.answer.unwrap_err().contains("duplicate tool call id"));
}

#[tokio::test]
async fn retry_budget_is_not_refilled() {
    let lost = || vec![E::Error(ModelError::NotSent)];
    let trace = survives_every_boundary(Case {
        replies: vec![lost(), invoke("call"), lost()],
        setup: |turn| turn.fallbacks.clear(),
        ..Case::default()
    })
    .await;
    assert_eq!(trace.requests.len(), 3);
    assert_eq!(trace.answer.unwrap_err(), "Provider(NotSent)");
}

fn cooling() -> Case {
    let limited = vec![E::Error(ModelError::RateLimited {
        retry_after: Some(Duration::from_secs(50)),
    })];
    Case {
        // Asking the primary again within its wait would find no reply.
        replies: vec![invoke("call"), limited],
        backup: vec![invoke("call_b"), answer()],
        ..Case::default()
    }
}

#[tokio::test]
async fn failover_keeps_history_ownership_and_cooldowns() {
    let trace = survives_every_boundary(cooling()).await;
    assert_eq!((trace.requests.len(), trace.backup.len()), (2, 2));
    assert_eq!(
        trace.answer.as_ref().unwrap()["provider"]["provider"],
        "backup"
    );
}

#[tokio::test]
async fn parked_time_shortens_cooldowns_but_not_the_active_budget() {
    let case = cooling();
    let first = Process::first(&case, Some(3));
    first.run(&case).await.unwrap_err();
    let saved = first.host.states.lock().unwrap().pop().unwrap();
    let mut second = first.successor(&case);
    second.primary = Script::new("a", [answer()]);
    let mut state = saved.load().unwrap();
    let active = state.active_time();
    state.parked_for(Duration::from_secs(50));
    assert_eq!(state.active_time(), active);
    let result = second
        .resume(&case, &Saved {
            step: state.to_step().unwrap(),
            ..saved
        })
        .await
        .unwrap();
    assert_eq!(result.provider.provider, "a");
}

#[tokio::test]
async fn a_compacted_prefix_is_not_paid_for_twice() {
    let trace = survives_every_boundary(Case {
        replies: vec![
            invoke("old"),
            vec![E::Error(ModelError::ContextLengthExceeded)],
            invoke("new"),
            answer(),
        ],
        ..Case::default()
    })
    .await;
    assert_eq!(trace.requests.len(), 4);
    assert_eq!(trace.requests[3].0[0], ChatMessage::user("summary so far"));
}

#[tokio::test]
async fn finished_children_keep_their_slots_and_usage() {
    let spawn = |id| one(id, "spawn_agent", r#"{"task":"look"}"#);
    let case = Case {
        replies: vec![spawn("child"), answer(), spawn("extra"), answer()],
        setup: |turn| turn.tools.push(spawn_agent_schema()),
        delegation: Some(Delegation {
            max_children: 1,
            timeout: Duration::from_secs(60),
            ..Delegation::default()
        }),
        ..Case::default()
    };
    // A child's own before_agent_start would count as another start.
    let first = Process::first(&case, Some(1));
    first.run(&case).await.unwrap_err();
    let saved = first.host.states.lock().unwrap().pop().unwrap();
    for delegates in [true, false] {
        let mut second = Process::new(
            &case,
            case.replies[2..].to_vec().into(),
            VecDeque::new(),
            VecDeque::new(),
            None,
        );
        if !delegates {
            second.host.delegation = None;
        }
        let result = second.resume(&case, &saved).await.unwrap();
        assert_eq!(result.usage.input_tokens, 20);
        let refused = second.primary.requests.lock().unwrap()[1]
            .0
            .iter()
            .any(|message| {
                matches!(message, ChatMessage::Tool { content, .. }
                    if content.contains("Sub-agent limit reached"))
            });
        assert_eq!(refused, delegates);
    }
}

#[tokio::test]
async fn timeout_counts_active_time_only() {
    let case = Case {
        replies: vec![invoke("one"), invoke("two"), answer()],
        setup: |turn| turn.limits.timeout = Some(Duration::from_secs(8)),
        ..Case::default()
    };
    let trace = survives_every_boundary(Case {
        replies: case.replies.clone(),
        setup: case.setup,
        ..Case::default()
    })
    .await;
    let active: Vec<_> = trace
        .states
        .iter()
        .map(|state| state["active"]["secs"].as_u64().unwrap())
        .collect();
    assert_eq!(active, [0, 1, 1, 2]);

    let first = Process::first(&case, Some(3));
    first.run(&case).await.unwrap_err();
    let saved = first.host.states.lock().unwrap().pop().unwrap();
    // The next process starts whenever it likes, on another clock.
    let second = first.successor(&case);
    *second.host.clock.lock().unwrap() += Duration::from_secs(86_400);
    second.resume(&case, &saved).await.unwrap();
    assert_eq!(*second.host.sleeps.lock().unwrap(), [Duration::from_secs(
        6
    )]);
}

#[tokio::test]
async fn a_spent_timeout_stops_before_any_dispatch() {
    let case = Case {
        replies: vec![invoke("one"), answer()],
        setup: |turn| turn.limits.timeout = Some(Duration::from_secs(5)),
        ..Case::default()
    };
    let first = Process::first(&case, Some(0));
    first.run(&case).await.unwrap_err();
    let saved = first.host.states.lock().unwrap().pop().unwrap();
    let mut state = saved.load().unwrap();
    state.spend(Duration::from_secs(4));
    assert_eq!(state.active_time(), Duration::from_secs(4));
    state.spend(Duration::from_secs(1));
    let saved = Saved {
        step: state.to_step().unwrap(),
        ..saved
    };
    state.spend(Duration::MAX);
    assert_eq!(state.active_time(), Duration::MAX);
    let second = first.successor(&case);
    let error = second.resume(&case, &saved).await.unwrap_err();
    assert!(matches!(error, Error::Timeout));
    assert!(second.host.sleeps.lock().unwrap().is_empty());
    assert!(second.host.executions.lock().unwrap().is_empty());
    assert!(second.primary.requests.lock().unwrap().is_empty());
    assert_eq!(second.host.finished(), 1);
}
