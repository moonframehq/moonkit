//! Stop inside a batch. Each call is recorded on its own, and only those
//! without an outcome run after the restart.
use {
    super::{log::Saved, *},
    moonkit_harness::{
        AgentRunResult, Certainty, Delegation, RunRecorder, RunState, SettledTool, StateError,
        ToolAudience, ToolCatalog, ToolExecution, ToolHookAction, ToolIntent, ToolReport,
        ToolSource, resume, resume_lazy, run_lazy, spawn_agent_schema,
    },
    std::{collections::HashMap, time::Instant},
};

#[path = "approval_clock.rs"]
mod approval_clock;
#[path = "closing.rs"]
mod closing;

/// All that survives a process.
#[derive(Default)]
struct Disk {
    saved: Saved,
    intents: Vec<Vec<u8>>,
    settled: Vec<Vec<u8>>,
}

impl Disk {
    fn state(&self) -> RunState<'static> {
        self.saved.load().unwrap()
    }

    fn intent(&self, id: &str) -> ToolIntent<'static> {
        self.intents
            .iter()
            .map(|bytes| ToolIntent::from_slice(bytes).unwrap())
            .find(|intent| intent.call().id == id)
            .unwrap()
    }

    fn settled(&self) -> Vec<SettledTool<'static>> {
        self.settled
            .iter()
            .map(|bytes| SettledTool::from_slice(bytes).unwrap())
            .collect()
    }

    fn certainties(&self) -> Vec<(String, Certainty)> {
        self.settled()
            .iter()
            .map(|settled| (settled.call().id.clone(), settled.certainty()))
            .collect()
    }

    /// The saved state with every outcome that was recorded.
    fn partial(&self) -> RunState<'static> {
        let mut state = self.state();
        for settled in self.settled() {
            state.settle(settled).unwrap();
        }
        state
    }
}

#[derive(Default)]
struct Site {
    disk: Mutex<Disk>,
    trace: Mutex<Vec<String>>,
    /// Calls that answer only once released, or never.
    gates: Mutex<HashMap<&'static str, oneshot::Receiver<()>>>,
    approvals: Mutex<HashMap<&'static str, oneshot::Receiver<()>>>,
    reports: HashMap<&'static str, ToolReport>,
    denied: Option<&'static str>,
    /// Refuse to record this step.
    broken: Option<&'static str>,
    accepts: Option<&'static str>,
    /// The step at which the turn is cancelled.
    stop: Mutex<Option<(&'static str, oneshot::Sender<()>)>>,
    cancelled: Mutex<Option<oneshot::Receiver<()>>>,
    delegation: Option<Delegation>,
}

impl Site {
    fn note(&self, step: &str, id: &str) -> Result<()> {
        let step = format!("{step} {id}");
        let broken = self.broken == Some(step.as_str());
        if let Some((_, stop)) = self.stop.lock().unwrap().take_if(|(at, _)| *at == step) {
            stop.send(()).unwrap();
        }
        self.trace.lock().unwrap().push(step);
        if broken {
            return Err(Error::Blocked("disk full".into()));
        }
        Ok(())
    }

    fn steps(&self, step: &str) -> Vec<String> {
        let trace = self.trace.lock().unwrap();
        trace
            .iter()
            .filter_map(|line| line.strip_prefix(step)?.strip_prefix(' '))
            .map(str::to_owned)
            .collect()
    }

    fn stop_at(&self, step: &'static str) {
        let (stop, cancelled) = oneshot::channel();
        *self.stop.lock().unwrap() = Some((step, stop));
        *self.cancelled.lock().unwrap() = Some(cancelled);
    }

    fn hold(&self, id: &'static str) -> oneshot::Sender<()> {
        let (release, gate) = oneshot::channel();
        self.gates.lock().unwrap().insert(id, gate);
        release
    }
}

#[async_trait]
impl RunRecorder for Site {
    async fn record(&self, state: &RunState<'_>) -> Result<()> {
        let mut disk = self.disk.lock().unwrap();
        disk.intents.clear();
        disk.settled.clear();
        disk.saved.store(state)
    }

    async fn tool_intended(&self, intent: &ToolIntent<'_>) -> Result<()> {
        self.note("intend", &intent.call().id)?;
        self.disk.lock().unwrap().intents.push(intent.to_vec()?);
        Ok(())
    }

    async fn tool_settled(&self, settled: &SettledTool<'_>) -> Result<()> {
        self.note("settle", &settled.call().id)?;
        self.disk.lock().unwrap().settled.push(settled.to_vec()?);
        Ok(())
    }

    fn accepts_uncertain(&self, call: &ToolCall) -> bool {
        self.accepts == Some(&call.id)
    }
}

#[async_trait]
impl Host for Site {
    fn event(&self, event: RunnerEvent) {
        if let RunnerEvent::ToolCallStart { id, .. } = &event {
            self.note("start", id).unwrap();
        }
        if let RunnerEvent::ToolCallEnd { id, .. } = &event {
            self.note("end", id).unwrap();
        }
        if let RunnerEvent::SubAgentStart { id, .. } = &event {
            self.note("child", id).unwrap();
        }
    }

    fn child_event(&self, _: &str, event: RunnerEvent) {
        if let RunnerEvent::ToolCallStart { id, .. } = &event {
            self.note("nested", id).unwrap();
        }
    }

    /// Only a tool's own timeout elapses here.
    async fn sleep(&self, delay: Duration) {
        if delay != Duration::from_secs(7) {
            std::future::pending().await
        }
    }

    async fn cancelled(&self) {
        let cancelled = self.cancelled.lock().unwrap().take();
        match cancelled {
            Some(cancelled) => cancelled.await.unwrap(),
            None => std::future::pending().await,
        }
    }

    fn run_recorder(&self) -> Option<&dyn RunRecorder> {
        Some(self)
    }

    fn delegation(&self) -> Option<Delegation> {
        self.delegation.clone()
    }

    async fn before_tool_call(&self, call: &ToolCall) -> ToolHookAction {
        if call.id == "rewritten" {
            return ToolHookAction::ModifyPayload(json!({"value":99}));
        }
        ToolHookAction::Continue
    }

    async fn approve(&self, call: &ToolCall) -> Approval {
        self.note("approve", &call.id).unwrap();
        let gate = self.approvals.lock().unwrap().remove(call.id.as_str());
        if let Some(gate) = gate {
            let _ = gate.await;
        }
        if self.denied == Some(&call.id) {
            return Approval::Deny("no".into());
        }
        Approval::Allow
    }

    async fn execute_reported(&self, call: &ToolCall) -> ToolReport {
        self.note("execute", &call.id).unwrap();
        let gate = self.gates.lock().unwrap().remove(call.id.as_str());
        if let Some(gate) = gate {
            let _ = gate.await;
        }
        self.reports
            .get(call.id.as_str())
            .cloned()
            .unwrap_or_else(|| ToolOutcome::Success(call.arguments.clone()).into())
    }

    async fn after_tool_call(&self, call: &ToolCall, _: ToolExecution<'_>) {
        self.note("after", &call.id).unwrap();
    }

    async fn tool_result_persist(&self, call: &ToolCall, _: &Value) -> ToolHookAction {
        self.note("persist", &call.id).unwrap();
        ToolHookAction::Continue
    }
}

fn calls(calls: &[(&str, &str, &str)]) -> Vec<E> {
    let mut events = Vec::new();
    for (index, (id, name, args)) in calls.iter().enumerate() {
        events.extend(call(index, id, name, args));
    }
    events.push(done());
    events
}

fn three(first: &str, second: &str) -> Vec<E> {
    calls(&[
        (first, "functions_double_1", r#"{"value":"1"}"#),
        (second, "double", r#"{"value":1}"#),
        ("third", "double", r#"{"value":3}"#),
    ])
}

/// `done` also ends the turn without a nudge.
fn finish() -> Vec<E> {
    vec![E::Delta("done".into()), done()]
}

fn reports() -> HashMap<&'static str, ToolReport> {
    HashMap::from([
        ("fail1", ToolOutcome::Failure("no such file".into()).into()),
        ("fail2", ToolOutcome::Failure("no such file".into()).into()),
        (
            "logical",
            ToolOutcome::Success(json!({"success":false})).into(),
        ),
        (
            "image",
            ToolOutcome::Image {
                media_type: "image/png".into(),
                data: "eA==".into(),
            }
            .into(),
        ),
    ])
}

fn same(left: &AgentRunResult, right: &AgentRunResult) {
    assert_eq!(left.messages, right.messages);
    assert_eq!(left.usage, right.usage);
    assert_eq!(left.iterations, right.iterations);
    assert_eq!(left.tool_calls_made, right.tool_calls_made);
}

fn empty(script: &Arc<Script>) -> Turn {
    let mut turn = turn(script);
    turn.messages.clear();
    turn
}

/// Run until the third call is under way, then lose the process.
async fn die_in_third(script: &Arc<Script>, site: Site, catalog: Option<&ToolCatalog>) -> Site {
    let _never = site.hold("third");
    let mut turn = turn(script);
    {
        let mut run: futures::future::BoxFuture<'_, _> = match catalog {
            Some(catalog) => {
                turn.tools.clear();
                Box::pin(run_lazy(turn, &site, catalog, ToolAudience::Trusted))
            },
            None => Box::pin(run(turn, &site)),
        };
        assert!(poll!(&mut run).is_pending());
    }
    assert_eq!(script.requests.lock().unwrap().len(), 1);
    assert_eq!(site.disk.lock().unwrap().settled.len(), 2);
    site
}

#[tokio::test]
async fn only_the_interrupted_call_runs_after_a_restart() {
    for (first, second) in [("a", "rewritten"), ("fail1", "fail2"), ("image", "logical")] {
        let replies = || [three(first, second), finish()];
        let whole = Script::new("vision", replies());
        let site = Site {
            reports: reports(),
            ..Site::default()
        };
        let expected = run(turn(&whole), &site).await.unwrap();
        let sent = whole.requests.lock().unwrap()[1].clone();

        for replayable in [true, false] {
            let script = Script::new("vision", replies());
            let site = Site {
                reports: reports(),
                ..Site::default()
            };
            let before = die_in_third(&script, site, None).await;
            assert_eq!(before.steps("execute"), [first, second, "third"]);
            assert!(before.steps("persist").is_empty());
            let disk = std::mem::take(&mut *before.disk.lock().unwrap());
            drop(before);

            let after = Site {
                reports: reports(),
                ..Site::default()
            };
            let mut state = disk.partial();
            let intent = disk.intent("third");
            if replayable {
                state.retry(&intent).unwrap();
            } else {
                // First without an answer: nothing may run.
                let mut open = disk.partial();
                open.settle(intent.clone().interrupted()).unwrap();
                let error = resume(empty(&script), &after, open).await.unwrap_err();
                assert!(
                    matches!(error, Error::State(StateError::UncertainCall { call_id })
                    if call_id == "third")
                );
                assert!(after.trace.lock().unwrap().is_empty());
                let found = ToolOutcome::Success(json!({"value":3}));
                state.settle(intent.interrupted().resolved(found)).unwrap();
            }
            // Outcomes are part of the state, so one blob is enough.
            let state = RunState::from_step(&state.to_step().unwrap(), &disk.saved.log).unwrap();
            let result = resume(empty(&script), &after, state).await.unwrap();

            same(&result, &expected);
            let requests = script.requests.lock().unwrap();
            assert_eq!(requests.len(), 2);
            assert_eq!(requests[1], sent);
            let ran: &[&str] = if replayable {
                &["third"]
            } else {
                &[]
            };
            for step in ["approve", "intend", "execute", "settle", "after"] {
                assert_eq!(after.steps(step), ran, "{step}");
            }
            for step in ["end", "persist"] {
                assert_eq!(after.steps(step), [first, second, "third"], "{step}");
            }
        }
    }
}

#[tokio::test]
async fn a_settled_lookup_still_activates_its_tool() {
    let mut catalog = ToolCatalog::default();
    for name in ["double", "extra"] {
        catalog.register_public(json!({"name":name})).unwrap();
    }
    let find = |id, args| (id, "tool_search", args);
    let script = Script::new("a", [
        calls(&[
            find("show", r#"{"name":"double"}"#),
            ("denied", "missing", "{}"),
            ("third", "tool_search", r#"{"name":"extra"}"#),
        ]),
        finish(),
    ]);
    // The lookup has no effect and is never held, so wait for its approval.
    let site = Site::default();
    let (_never, gate) = oneshot::channel();
    site.approvals.lock().unwrap().insert("third", gate);
    let before = die_in_third(&script, site, Some(&catalog)).await;
    let disk = std::mem::take(&mut *before.disk.lock().unwrap());
    // Neither a search nor an unknown tool is an action.
    assert!(disk.intents.is_empty());
    assert_eq!(disk.certainties(), [
        ("show".into(), Certainty::Completed),
        ("denied".into(), Certainty::NotDispatched)
    ]);
    let mut replaced = ToolCatalog::default();
    replaced.register_public(json!({"name":"extra"})).unwrap();
    let source = ToolSource::Mcp {
        server: "other".into(),
    };
    replaced.register(json!({"name":"double"}), source).unwrap();
    // A tool that is no longer the approved one stays hidden.
    for (catalog, tools) in [(catalog, 3), (replaced, 2)] {
        let script = Script::new("a", [finish()]);
        let mut turn = empty(&script);
        turn.tools.clear();
        let after = Site::default();
        let state = disk.partial();
        resume_lazy(turn, &after, &catalog, ToolAudience::Trusted, state)
            .await
            .unwrap();
        assert_eq!(after.steps("approve"), ["third"]);
        assert_eq!(script.requests.lock().unwrap()[0].1.len(), tools);
    }
}

#[tokio::test]
async fn intent_keeps_private_arguments_apart_from_the_models_call() {
    let script = Script::new("a", [three("a", "rewritten"), finish()]);
    let before = die_in_third(&script, Site::default(), None).await;
    let disk = before.disk.lock().unwrap();
    let intent = disk.intent("rewritten");
    assert_eq!(intent.call().arguments, json!({"value":1}));
    assert_eq!(intent.arguments(), &json!({"value":99}));
    // The model's call is already normalized.
    assert_eq!(disk.intent("a").call().name, "double");
    assert_eq!(disk.intent("a").arguments(), &json!({"value":1}));
    assert!(!format!("{intent:?} {:?}", disk.settled()).contains("99"));
}

#[tokio::test]
async fn unknown_and_repeated_outcomes_are_refused() {
    let script = Script::new("a", [three("a", "b"), finish()]);
    let before = die_in_third(&script, Site::default(), None).await;
    let disk = std::mem::take(&mut *before.disk.lock().unwrap());
    let again = || disk.settled().remove(0);
    let twice = StateError::SettledTwice {
        call_id: "a".into(),
    };
    let mut state = disk.partial();
    assert_eq!(state.settle(again()).unwrap_err(), twice);
    assert_eq!(state.retry(&disk.intent("a")).unwrap_err(), twice);

    let other = Script::new("a", [invoke("other"), finish()]);
    let site = Site::default();
    let _never = site.hold("other");
    {
        let mut run = Box::pin(run(turn(&other), &site));
        assert!(poll!(&mut run).is_pending());
    }
    let unknown = StateError::UnknownCall {
        call_id: "a".into(),
    };
    let mut state = site.disk.lock().unwrap().state();
    assert_eq!(state.settle(again()).unwrap_err(), unknown);

    // Also when the bytes were put together some other way.
    let mut saved: Value = serde_json::from_slice(&disk.partial().to_step().unwrap()).unwrap();
    let settled = saved.pointer_mut("/next/RunTools/settled").unwrap();
    settled[1] = settled[0].clone();
    let error = disk.saved.with(&saved).load().unwrap_err();
    assert_eq!(error, twice);

    // A state between batches has no open call.
    let site = Site::default();
    let script = Script::new("a", [invoke("call"), finish()]);
    run(turn(&script), &site).await.unwrap();
    let mut state = site.disk.lock().unwrap().state();
    assert_eq!(state.settle(again()).unwrap_err(), unknown);

    let bytes = br#"{"version":9}"#;
    let error = StateError::UnsupportedVersion(9);
    assert_eq!(SettledTool::from_slice(bytes).unwrap_err(), error);
    assert_eq!(ToolIntent::from_slice(bytes).unwrap_err(), error);
}

fn uncertain(outcome: ToolOutcome) -> ToolReport {
    ToolReport {
        outcome,
        certainty: Certainty::Uncertain,
    }
}

#[tokio::test]
async fn an_uncertain_call_lets_running_siblings_settle_and_ends_the_run() {
    let script = Script::new("a", [three("lost", "slow"), finish()]);
    let site = Site {
        reports: HashMap::from([("lost", uncertain(ToolOutcome::Failure("no reply".into())))]),
        ..Site::default()
    };
    let lose = site.hold("lost");
    let release = site.hold("slow");
    // The third is queued and must not start any more.
    let mut input = turn(&script);
    input.limits.max_parallel_tools = 2;
    let mut task = Box::pin(run(input, &site));
    assert!(poll!(&mut task).is_pending());
    lose.send(()).unwrap();
    assert!(poll!(&mut task).is_pending());
    assert_eq!(site.steps("settle"), ["lost"]);
    release.send(()).unwrap();
    let error = task.await.unwrap_err();
    assert!(matches!(error, Error::Uncertain { call_ids } if call_ids == ["lost"]));
    assert_eq!(site.steps("execute"), ["lost", "slow"]);
    assert!(site.steps("persist").is_empty());
    assert_eq!(script.requests.lock().unwrap().len(), 1);
    let disk = std::mem::take(&mut *site.disk.lock().unwrap());
    assert_eq!(disk.certainties(), [
        ("lost".into(), Certainty::Uncertain),
        ("slow".into(), Certainty::Completed)
    ]);
    // Once resolved, the run goes on with the third.
    let mut state = disk.state();
    for settled in disk.settled() {
        let settled = match settled.certainty() {
            Certainty::Uncertain => settled.resolved(ToolOutcome::Success(json!("sent"))),
            Certainty::Completed | Certainty::NotDispatched => settled,
        };
        state.settle(settled).unwrap();
    }
    let after = Site::default();
    resume(empty(&script), &after, state).await.unwrap();
    assert_eq!(after.steps("execute"), ["third"]);
}

#[tokio::test]
async fn a_timeout_is_uncertain_and_a_harmless_read_may_go_on() {
    for accepts in [None, Some("read")] {
        let script = Script::new("a", [invoke("read"), finish()]);
        let site = Site {
            accepts,
            ..Site::default()
        };
        let _never = site.hold("read");
        let mut input = turn(&script);
        input.limits.tool_timeout = Some(Duration::from_secs(7));
        let mut task = Box::pin(run(input, &site));
        let std::task::Poll::Ready(result) = poll!(&mut task) else {
            unreachable!("the timer is ready")
        };
        assert_eq!(result.is_ok(), accepts.is_some());
        assert_eq!(site.steps("settle"), ["read"]);
        assert_eq!(
            script.requests.lock().unwrap().len(),
            if accepts.is_some() {
                2
            } else {
                1
            }
        );
    }
}

#[tokio::test]
async fn a_recorder_error_prevents_dispatch_and_drains_what_runs() {
    for (broken, ran, settled) in [
        ("intend second", vec!["slow"], vec!["slow"]),
        ("settle second", vec!["slow", "second"], vec!["slow"]),
    ] {
        let script = Script::new("a", [three("slow", "second")]);
        let site = Site {
            broken: Some(broken),
            ..Site::default()
        };
        // The third waits for a person, who must not hold up the stop.
        let (_never, approval) = oneshot::channel();
        site.approvals.lock().unwrap().insert("third", approval);
        let release = site.hold("slow");
        let mut task = Box::pin(run(turn(&script), &site));
        assert!(poll!(&mut task).is_pending(), "{broken}");
        release.send(()).unwrap();
        let std::task::Poll::Ready(result) = poll!(&mut task) else {
            unreachable!("nothing runs any more")
        };
        assert!(matches!(result, Err(Error::Blocked(reason)) if reason == "disk full"));
        assert_eq!(site.steps("execute"), ran);
        let recorded: Vec<_> = site.disk.lock().unwrap().certainties();
        let recorded: Vec<_> = recorded.iter().map(|(id, _)| id.as_str()).collect();
        assert_eq!(recorded, settled);
    }
}

/// Otherwise the intent alone would say that it may have run.
#[tokio::test]
async fn a_call_stopped_before_it_starts_is_recorded_as_not_run() {
    for step in ["intend second", "start second"] {
        let script = Script::new("a", [three("first", "second")]);
        let site = Site::default();
        site.stop_at(step);
        let mut input = turn(&script);
        input.limits.max_parallel_tools = 1;
        let error = run(input, &site).await.unwrap_err();
        assert!(matches!(error, Error::Cancelled), "{step}");
        assert_eq!(site.steps("intend"), ["first", "second"]);
        assert_eq!(site.steps("execute"), ["first"]);
        let recorded = site.disk.lock().unwrap().certainties();
        assert_eq!(recorded, [
            ("first".into(), Certainty::Completed),
            ("second".into(), Certainty::NotDispatched)
        ]);
    }
}

fn delegating() -> Site {
    Site {
        delegation: Some(Delegation {
            max_children: 2,
            allowed_tools: vec!["double".into()],
            ..Delegation::default()
        }),
        ..Site::default()
    }
}

fn family(script: &Arc<Script>) -> Turn {
    let mut turn = turn(script);
    turn.tools.push(spawn_agent_schema());
    turn
}

const TASK: &str = r#"{"task":"look"}"#;

#[tokio::test]
async fn children_are_counted_once_across_a_restart() {
    let batch = calls(&[
        ("one", "spawn_agent", TASK),
        ("third", "double", r#"{"value":3}"#),
    ]);
    let extra = calls(&[
        ("two", "spawn_agent", TASK),
        ("too_many", "spawn_agent", TASK),
    ]);
    let replies = || [batch.clone(), answer(), extra.clone(), answer(), finish()];
    let whole = Script::new("a", replies());
    let expected = run(family(&whole), &delegating()).await.unwrap();
    assert_eq!(expected.usage.input_tokens, 25);

    let script = Script::new("a", replies());
    let before = delegating();
    let _never = before.hold("third");
    {
        let mut task = Box::pin(run(family(&script), &before));
        assert!(poll!(&mut task).is_pending());
    }
    let disk = std::mem::take(&mut *before.disk.lock().unwrap());
    assert_eq!(disk.certainties(), [("one".into(), Certainty::Completed)]);
    let mut state = disk.partial();
    // Known from the intent as well. The same total counts once.
    state.retry(&disk.intent("third")).unwrap();
    assert_eq!(state.usage().input_tokens, 10);
    let after = delegating();
    let mut turn = family(&script);
    turn.messages.clear();
    let result = resume(turn, &after, state).await.unwrap();
    same(&result, &expected);
    assert_eq!(after.steps("child"), ["two"]);
    // A refused child is no action. It did not run.
    assert_eq!(after.steps("intend"), ["third", "two"]);
}

#[tokio::test]
async fn an_interrupted_child_keeps_its_slot_and_its_number() {
    let nested = || calls(&[("inner", "double", r#"{"value":1}"#)]);
    let spawn = calls(&[("one", "spawn_agent", TASK)]);
    let script = Script::new("a", [spawn, nested(), nested(), answer(), finish()]);
    let before = delegating();
    let _never = before.hold("moonkit-child-1:inner");
    {
        let mut task = Box::pin(run(family(&script), &before));
        assert!(poll!(&mut task).is_pending());
    }
    let disk = std::mem::take(&mut *before.disk.lock().unwrap());
    assert!(disk.settled.is_empty());
    let mut state = disk.state();
    state.retry(&disk.intent("one")).unwrap();
    let after = delegating();
    let mut turn = family(&script);
    turn.messages.clear();
    resume(turn, &after, state).await.unwrap();
    assert_eq!(after.steps("nested"), ["moonkit-child-2:inner"]);
    assert_eq!(after.steps("execute"), ["moonkit-child-2:inner"]);
}

#[tokio::test]
async fn a_childs_open_action_makes_the_whole_call_uncertain() {
    for lost in [true, false] {
        let script = Script::new("a", [
            calls(&[("one", "spawn_agent", TASK)]),
            invoke("inner"),
            answer(),
            finish(),
        ]);
        let mut site = delegating();
        if lost {
            let report = uncertain(ToolOutcome::Failure("no reply".into()));
            site.reports.insert("moonkit-child-1:inner", report);
        }
        let result = run(family(&script), &site).await;
        assert_eq!(matches!(result, Err(Error::Uncertain { .. })), lost);
        assert_eq!(result.is_ok(), !lost);
        // Only the top-level call is recorded.
        assert_eq!(site.steps("settle"), ["one"]);
    }
}
