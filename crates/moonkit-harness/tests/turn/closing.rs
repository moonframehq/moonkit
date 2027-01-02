//! End a run with an unfinished batch. Its history must read exactly as if
//! the batch had completed with the open calls refused.
use {
    super::*,
    moonkit_harness::Transcript,
    moonkit_llm::{ContentPart, UserContent},
};

const STOPPED: &str = "The run was stopped.";

/// Completes the batch through the runner, refusing what is open, and keeps
/// what the checkpoint showed.
#[derive(Default)]
struct Reference {
    shown: Mutex<Vec<ChatMessage>>,
}

fn persist(call: &ToolCall, result: &Value) -> ToolHookAction {
    assert!(call.metadata.is_none());
    match call.id.as_str() {
        "secret" => ToolHookAction::Block("private".into()),
        "redacted" => ToolHookAction::ModifyPayload(json!({"result":"cut"})),
        "hidden_image" => {
            assert!(result["result"].is_string());
            ToolHookAction::Block("no pictures".into())
        },
        _ => ToolHookAction::Continue,
    }
}

#[async_trait]
impl Host for Reference {
    fn event(&self, _: RunnerEvent) {}

    async fn sleep(&self, _: Duration) {
        std::future::pending().await
    }

    async fn approve(&self, _: &ToolCall) -> Approval {
        Approval::Deny(STOPPED.into())
    }

    async fn tool_result_persist(&self, call: &ToolCall, result: &Value) -> ToolHookAction {
        persist(call, result)
    }

    async fn checkpoint(&self, messages: &[ChatMessage]) -> Result<()> {
        *self.shown.lock().unwrap() = messages.to_vec();
        Err(Error::Blocked("the run is over".into()))
    }
}

/// Only results may reach the host. Anything else is a step too many.
#[derive(Default)]
struct Clerk {
    persisted: Mutex<Vec<String>>,
}

#[async_trait]
impl Host for Clerk {
    fn event(&self, event: RunnerEvent) {
        unreachable!("{event:?}")
    }

    fn now(&self) -> Instant {
        unreachable!("no time passes")
    }

    async fn sleep(&self, _: Duration) {
        unreachable!("nothing waits")
    }

    async fn cancelled(&self) {
        unreachable!("nothing to cancel")
    }

    async fn approve(&self, _: &ToolCall) -> Approval {
        unreachable!("nothing runs")
    }

    async fn steer(&self) -> Vec<String> {
        unreachable!("no next step")
    }

    fn run_recorder(&self) -> Option<&dyn RunRecorder> {
        unreachable!("no next step")
    }

    async fn checkpoint(&self, _: &[ChatMessage]) -> Result<()> {
        unreachable!("the caller gets the history")
    }

    async fn tool_result_persist(&self, call: &ToolCall, result: &Value) -> ToolHookAction {
        self.persisted.lock().unwrap().push(call.id.clone());
        persist(call, result)
    }
}

async fn close(state: RunState<'_>) -> Vec<ChatMessage> {
    state
        .close(&Clerk::default(), |call| {
            assert!(call.metadata.is_none());
            STOPPED.into()
        })
        .await
}

fn signed(id: &str) -> Vec<E> {
    let mut events = vec![E::ReasoningDelta(format!("thought about {id}"))];
    events.extend(call(0, id, "double", r#"{"value":1}"#));
    if let Some(E::ToolCallStart { metadata, .. }) = events.get_mut(1) {
        *metadata = json!({"thought_signature":format!("signed {id}")})
            .as_object()
            .cloned();
    }
    events
}

fn image_report(data: &str) -> ToolReport {
    ToolOutcome::Image {
        media_type: "image/png".into(),
        data: data.into(),
    }
    .into()
}

/// Every feature that shapes a checkpoint: an image to replace, one omitted
/// from requests, a fallback that owns the last part, hooks and a limit.
async fn interrupted() -> (Disk, Arc<Script>, Arc<Script>) {
    let mut first = signed("old_image");
    first.push(done());
    let mut last = signed("image");
    for (index, id) in ["secret", "redacted", "large", "hidden_image", "third"]
        .iter()
        .enumerate()
    {
        last.extend(call(index + 1, id, "double", r#"{"value":1}"#));
    }
    last.push(done());
    let primary = Script::new("vision", [first, vec![E::Error(ModelError::QuotaExceeded)]]);
    let backup = Script::new("vision", [last]);
    let site = Site {
        reports: HashMap::from([
            ("old_image", image_report("b2xk")),
            ("image", image_report("bmV3")),
            ("hidden_image", image_report("aGlkZGVu")),
            (
                "large",
                ToolOutcome::Success("word ".repeat(200).into()).into(),
            ),
        ]),
        ..Site::default()
    };
    let _never = site.hold("third");
    let mut input = input(&primary, &backup);
    input.messages = vec![
        ChatMessage::user_multimodal(vec![ContentPart::Image {
            media_type: "image/png".into(),
            data: "x".repeat(8 * 1024 * 1024),
        }]),
        ChatMessage::user("look"),
    ];
    input.limits.max_tool_result_bytes = 100;
    {
        let mut task = Box::pin(run(input, &site));
        assert!(poll!(&mut task).is_pending());
    }
    let disk = std::mem::take(&mut *site.disk.lock().unwrap());
    (disk, primary, backup)
}

fn input(primary: &Arc<Script>, backup: &Arc<Script>) -> Turn {
    let mut turn = empty(primary);
    turn.fallbacks.push(backup.clone());
    turn
}

#[tokio::test]
async fn closing_shows_what_the_checkpoint_of_a_complete_batch_would() {
    let (disk, primary, backup) = interrupted().await;
    let mut log = disk.saved.log.clone();
    let state = disk.partial();
    let step = state.to_step().unwrap();
    let reference = Reference::default();
    resume(input(&primary, &backup), &reference, state)
        .await
        .unwrap_err();
    let clerk = Clerk::default();
    let state = RunState::from_step(&step, &log).unwrap();
    let messages = state.close(&clerk, |_| STOPPED.into()).await;
    assert_eq!(messages, *reference.shown.lock().unwrap());
    assert_eq!(*clerk.persisted.lock().unwrap(), [
        "image",
        "secret",
        "redacted",
        "large",
        "hidden_image",
        "third"
    ]);

    // The same end, as the last records of the log.
    let state = RunState::from_step(&step, &log).unwrap();
    let (again, transcript) = state
        .close_recorded(&Clerk::default(), |_| STOPPED.into())
        .await
        .unwrap();
    assert_eq!(again, messages);
    log.extend(
        transcript
            .changes()
            .iter()
            .map(|record| record.bytes().into()),
    );
    let name = Transcript::from_slice(&transcript.to_vec().unwrap()).unwrap();
    assert_eq!(name.history(&log).unwrap(), messages);

    // What made this comparison worth it.
    let images: Vec<_> = messages
        .iter()
        .filter_map(|message| match message {
            ChatMessage::User {
                content: UserContent::Multimodal(parts),
                ..
            } => parts.last(),
            ChatMessage::System { .. }
            | ChatMessage::User { .. }
            | ChatMessage::Assistant { .. }
            | ChatMessage::Tool { .. } => None,
        })
        .map(|part| match part {
            ContentPart::Image { data, .. } => data.len(),
            ContentPart::Text(_) => 0,
        })
        .collect();
    assert_eq!(images, [8 * 1024 * 1024, 4]);
    let text = serde_json::to_string(&messages[1..]).unwrap();
    for shown in ["signed image", "thought about image", STOPPED, "cut"] {
        assert!(text.contains(shown), "{shown}");
    }
    // The first destination's private data does not outlive its turn.
    for hidden in ["signed old_image", "thought about old_image", "aGlkZGVu"] {
        assert!(!text.contains(hidden), "{hidden}");
    }
}

#[tokio::test]
async fn a_removed_provider_and_a_spent_timeout_do_not_keep_a_run_open() {
    let script = Script::new("a", [three("a", "b")]);
    let site = Site::default();
    let _never = site.hold("third");
    {
        let mut input = turn(&script);
        input.limits.timeout = Some(Duration::from_secs(10));
        let mut task = Box::pin(run(input, &site));
        assert!(poll!(&mut task).is_pending());
    }
    let disk = std::mem::take(&mut *site.disk.lock().unwrap());
    let state = || {
        let mut state = disk.partial();
        state.spend(Duration::from_secs(10));
        state
    };

    // Neither can be resumed just to be ended.
    let reference = Reference::default();
    let result = resume(empty(&script), &reference, state()).await;
    assert!(matches!(result, Err(Error::Timeout)));
    let other = Script::new("other", []);
    let result = resume(empty(&other), &reference, disk.partial()).await;
    assert!(matches!(
        result,
        Err(Error::State(StateError::Destination { .. }))
    ));

    drop(script);
    let messages = close(state()).await;
    assert_eq!(messages.len(), 5);
    assert_eq!(
        messages[4],
        ChatMessage::tool("third", json!({"error":STOPPED}).to_string())
    );
}

#[tokio::test]
async fn each_open_or_uncertain_call_gets_its_own_answer_and_no_intervention() {
    let script = Script::new("a", [three("fail1", "fail2")]);
    let site = Site {
        reports: reports(),
        ..Site::default()
    };
    let before = die_in_third(&script, site, None).await;
    let disk = std::mem::take(&mut *before.disk.lock().unwrap());
    let mut state = disk.state();
    state.settle(disk.intent("third").interrupted()).unwrap();
    state.settle(disk.settled().remove(0)).unwrap();
    let messages = state
        .close(&Clerk::default(), |call| format!("about {}", call.id))
        .await;
    let results: Vec<_> = messages
        .iter()
        .filter_map(|message| match message {
            ChatMessage::Tool { content, .. } => Some(content.as_str()),
            ChatMessage::System { .. }
            | ChatMessage::User { .. }
            | ChatMessage::Assistant { .. } => None,
        })
        .collect();
    assert_eq!(results, [
        r#"{"error":"no such file"}"#,
        r#"{"error":"about fail2"}"#,
        r#"{"error":"about third"}"#
    ]);
    // Two equal failures would have drawn a comment from the loop detector.
    assert!(matches!(messages.last(), Some(ChatMessage::Tool { .. })));
}

#[tokio::test]
async fn without_a_batch_the_conversation_is_as_saved() {
    let script = Script::new("a", [invoke("call"), finish()]);
    let site = Site::default();
    run(turn(&script), &site).await.unwrap();
    let state = site.disk.lock().unwrap().state();
    let messages = close(state).await;
    assert_eq!(messages, script.requests.lock().unwrap()[1].0);
}

#[tokio::test]
async fn an_action_found_without_its_intent_settles_the_call() {
    let script = Script::new("a", [three("a", "b"), finish()]);
    let before = die_in_third(&script, Site::default(), None).await;
    let disk = std::mem::take(&mut *before.disk.lock().unwrap());
    let mut state = disk.partial();
    let outcome = || ToolOutcome::Success(json!("sent"));
    let used = (state.active_time(), state.usage());
    assert_eq!(
        state.found("a", outcome()).unwrap_err(),
        StateError::SettledTwice {
            call_id: "a".into()
        }
    );
    assert_eq!(
        state.found("other", outcome()).unwrap_err(),
        StateError::UnknownCall {
            call_id: "other".into()
        }
    );
    let found = state.found("third", outcome()).unwrap();
    assert_eq!(found.certainty(), Certainty::Completed);
    let found = SettledTool::from_slice(&found.to_vec().unwrap()).unwrap();
    state.settle(found).unwrap();
    assert_eq!((state.active_time(), state.usage()), used);

    let after = Site::default();
    let result = resume(empty(&script), &after, state).await.unwrap();
    assert!(after.steps("execute").is_empty());
    assert_eq!(
        result.messages[4],
        ChatMessage::tool("third", json!({"result":"sent"}).to_string())
    );
}

#[tokio::test]
async fn an_image_found_for_a_model_that_cannot_see_stays_out() {
    for (name, seen) in [("a", false), ("vision", true)] {
        let script = Script::new(name, [three("a", "b")]);
        let before = die_in_third(&script, Site::default(), None).await;
        let mut state = before.disk.lock().unwrap().partial();
        let found = state.found("third", image_report("eA==").outcome).unwrap();
        state.settle(found).unwrap();
        let messages = close(state).await;
        assert_eq!(messages.len(), 5 + usize::from(seen));
        let text = serde_json::to_string(&messages).unwrap();
        assert_eq!(text.contains("eA=="), seen);
    }
}
