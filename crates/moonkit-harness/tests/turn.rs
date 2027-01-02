#![allow(clippy::unwrap_used, clippy::expect_used)]
use {
    async_trait::async_trait,
    futures::{channel::oneshot, poll, stream},
    moonkit_harness::{
        Approval, Delivery, Error, Host, Result, RunnerEvent, ToolOutcome, Turn, run,
    },
    moonkit_llm::{
        ChatMessage, CompactionMode, CompletionResponse, Error as ModelError, EventStream,
        LlmProvider, ProviderIdentity, StreamEvent as E, ToolCall, ToolMode, ToolRegistryMode,
        Usage,
    },
    serde_json::{Value, json},
    std::{
        collections::VecDeque,
        sync::{Arc, Mutex},
        time::Duration,
    },
};

type Request = (Vec<ChatMessage>, Vec<Value>);

#[derive(Default)]
struct Script {
    name: &'static str,
    scope: Option<&'static str>,
    replies: Mutex<VecDeque<Vec<E>>>,
    requests: Mutex<Vec<Request>>,
    completions: Mutex<VecDeque<moonkit_llm::Result<CompletionResponse>>>,
}
impl Script {
    fn new(name: &'static str, replies: impl IntoIterator<Item = Vec<E>>) -> Arc<Self> {
        Arc::new(Self {
            name,
            replies: Mutex::new(replies.into_iter().collect()),
            ..Self::default()
        })
    }

    fn complete_next(&self, text: &str) {
        self.completions
            .lock()
            .unwrap()
            .push_back(Ok(CompletionResponse {
                text: Some(text.into()),
                reasoning: None,
                tool_calls: vec![],
                usage: Usage {
                    input_tokens: 11,
                    ..Usage::default()
                },
            }));
    }
}
#[async_trait]
impl LlmProvider for Script {
    fn name(&self) -> &str {
        self.name
    }

    fn id(&self) -> &str {
        "model"
    }

    async fn complete(
        &self,
        messages: &[ChatMessage],
        tools: &[Value],
    ) -> moonkit_llm::Result<CompletionResponse> {
        self.requests
            .lock()
            .unwrap()
            .push((messages.to_vec(), tools.to_vec()));
        self.completions
            .lock()
            .unwrap()
            .pop_front()
            .expect("unexpected completion")
    }

    fn history_scope(&self) -> Option<String> {
        self.scope.map(str::to_owned)
    }

    fn supports_vision(&self) -> bool {
        self.name == "vision"
    }

    fn supports_tools(&self) -> bool {
        true
    }

    fn stream(&self, messages: Vec<ChatMessage>) -> EventStream<'_> {
        self.stream_with_tools(messages, vec![])
    }

    fn stream_with_tools(&self, messages: Vec<ChatMessage>, tools: Vec<Value>) -> EventStream<'_> {
        self.requests.lock().unwrap().push((messages, tools));
        Box::pin(stream::iter(
            self.replies
                .lock()
                .unwrap()
                .pop_front()
                .expect("unexpected attempt"),
        ))
    }
}

#[derive(Default)]
struct Recorder {
    events: Mutex<Vec<RunnerEvent>>,
    sleeps: Mutex<Vec<Duration>>,
    approvals: Mutex<Vec<ToolCall>>,
    executions: Mutex<Vec<String>>,
    denied: Option<String>,
    blocked: Option<String>,
    cancellation: Mutex<Option<oneshot::Receiver<()>>>,
    wait: Mutex<Option<oneshot::Receiver<()>>>,
    release: Mutex<Option<oneshot::Sender<()>>>,
}

#[async_trait]
impl Host for Recorder {
    fn event(&self, event: RunnerEvent) {
        self.events.lock().unwrap().push(event);
    }

    async fn sleep(&self, d: Duration) {
        self.sleeps.lock().unwrap().push(d);
    }

    async fn cancelled(&self) {
        let receiver = self.cancellation.lock().unwrap().take();
        if let Some(receiver) = receiver {
            receiver.await.unwrap();
            return;
        }
        std::future::pending().await
    }

    async fn before_llm_call(
        &self,
        id: &ProviderIdentity,
        _: &mut Vec<ChatMessage>,
        _: &[Value],
    ) -> Result<()> {
        if Some(&id.provider) == self.blocked.as_ref() {
            return Err(Error::Blocked("destination".into()));
        }
        Ok(())
    }

    async fn approve(&self, call: &ToolCall) -> Approval {
        self.approvals.lock().unwrap().push(call.clone());
        if Some(&call.id) == self.denied.as_ref() {
            return Approval::Deny("rejected".into());
        }
        Approval::Allow
    }

    async fn execute(&self, call: &ToolCall) -> ToolOutcome {
        if call.id.starts_with("image") {
            return ToolOutcome::Image {
                media_type: "image/png".into(),
                data: call.id.clone(),
            };
        }
        if call.id == "slow" {
            let wait = self.wait.lock().unwrap().take().unwrap();
            wait.await.unwrap();
        }
        if call.id == "fast" {
            self.release
                .lock()
                .unwrap()
                .take()
                .unwrap()
                .send(())
                .unwrap();
        }
        self.executions.lock().unwrap().push(call.id.clone());
        ToolOutcome::Success(call.arguments.clone())
    }
}

fn done() -> E {
    E::Done(Usage {
        input_tokens: 5,
        ..Usage::default()
    })
}
fn answer() -> Vec<E> {
    vec![E::Delta("all done".into()), done()]
}
fn call(index: usize, id: &str, name: &str, args: &str) -> Vec<E> {
    vec![
        E::ToolCallStart {
            id: id.into(),
            name: name.into(),
            metadata: None,
            index,
        },
        E::ToolCallArgumentsDelta {
            index,
            delta: args.into(),
        },
        E::ToolCallComplete { index },
    ]
}
fn invoke(id: &str) -> Vec<E> {
    let mut events = call(2, id, "double", r#"{"value":21}"#);
    events.push(done());
    events
}
fn turn(script: &Arc<Script>) -> Turn {
    let mut turn = Turn::new(script.clone(), vec![ChatMessage::user("double 21")]);
    turn.tools.push(json!({"name":"double","parameters":{"type":"object","required":["value"],"properties":{"value":{"type":"integer"}}}}));
    turn
}

#[tokio::test]
async fn retry_after_advances_backoff_and_never_reexecutes_a_prior_tool() {
    let script = Script::new("a", [
        invoke("call"),
        vec![E::Error(ModelError::RateLimited {
            retry_after: Some(Duration::from_millis(26)),
        })],
        vec![E::Error(ModelError::RateLimited { retry_after: None })],
        vec![E::Error(ModelError::NotSent)],
        answer(),
    ]);
    let host = Recorder::default();
    let result = run(turn(&script), &host).await.unwrap();
    assert_eq!(*host.sleeps.lock().unwrap(), [
        Duration::from_millis(26),
        Duration::from_secs(4),
        Duration::from_secs(2)
    ]);
    assert_eq!(*host.executions.lock().unwrap(), ["call"]);
    assert_eq!(result.usage.input_tokens, 10);
    assert_eq!(result.iterations, 2);
}

#[tokio::test]
async fn fallback_checks_policy_before_sending_and_returns_actual_identity() {
    for blocked in [true, false] {
        let primary = Script::new("a", [vec![E::Error(ModelError::QuotaExceeded)]]);
        let fallback = Script::new("b", [answer()]);
        let mut turn = turn(&primary);
        turn.fallbacks.push(fallback.clone());
        let host = Recorder {
            blocked: blocked.then(|| "b".into()),
            ..Recorder::default()
        };
        let result = run(turn, &host).await;
        if blocked {
            assert!(matches!(result, Err(Error::Blocked(_))));
            assert!(fallback.requests.lock().unwrap().is_empty());
        } else {
            assert_eq!(
                result.unwrap().provider,
                ProviderIdentity::new("b", "model")
            );
        }
        assert!(host.sleeps.lock().unwrap().is_empty());
    }
}

#[tokio::test]
async fn circuit_skips_a_repeatedly_failing_destination_across_turns() {
    let first = Script::new(
        "a",
        (0..3).map(|_| vec![E::Error(ModelError::Authentication)]),
    );
    let backup = Script::new("backup", (0..4).map(|_| answer()));
    let host = Recorder::default();
    let shared = moonkit_harness::CircuitBreakers::default();
    for _ in 0..4 {
        let mut turn = turn(&first);
        turn.fallbacks.push(backup.clone());
        turn.circuits = shared.clone();
        run(turn, &host).await.unwrap();
    }
    assert_eq!(first.requests.lock().unwrap().len(), 3);
}

#[tokio::test]
async fn lost_stream_before_output_never_spends_a_retry_or_fallback() {
    for first in [vec![], vec![E::Error(ModelError::UnexpectedEof)], vec![
        done(),
    ]] {
        for fallback in [false, true] {
            let script = Script::new("a", [first.clone()]);
            let other = Script::new("b", []);
            let host = Recorder::default();
            let mut input = turn(&script);
            if fallback {
                input.fallbacks.push(other.clone());
            }
            assert!(matches!(
                run(input, &host).await,
                Err(Error::Interrupted(
                    ModelError::UnexpectedEof | ModelError::EmptyStream
                ))
            ));
            assert_eq!(script.requests.lock().unwrap().len(), 1);
            assert!(other.requests.lock().unwrap().is_empty());
            assert!(host.sleeps.lock().unwrap().is_empty());
        }
    }
}

#[tokio::test]
async fn a_truncated_call_or_answer_never_fails_over() {
    let mut unfinished = invoke("no_end");
    unfinished.remove(2);
    let mut truncated = invoke("no_done");
    truncated.pop();
    let mut cut = call(1, "cut", "double", r#"{"value":2"#);
    cut.push(done());
    for events in [
        unfinished,
        truncated,
        cut,
        vec![E::Delta("started".into())],
        vec![
            E::ReasoningDelta("thought".into()),
            E::Error(ModelError::Unavailable),
        ],
    ] {
        let first = Script::new("a", [events]);
        let mut turn = turn(&first);
        turn.fallbacks.push(Script::new("b", []));
        let host = Recorder::default();
        assert!(matches!(run(turn, &host).await, Err(Error::Interrupted(_))));
        assert!(host.executions.lock().unwrap().is_empty());
        assert!(host.sleeps.lock().unwrap().is_empty());
        assert_eq!(
            host.events
                .lock()
                .unwrap()
                .iter()
                .filter(|event| matches!(event, RunnerEvent::Finished(Err(_))))
                .count(),
            1
        );
    }
}

#[tokio::test]
async fn interleaved_tools_finish_concurrently_but_replies_follow_first_appearance() {
    let mut events = vec![];
    let mut slow = call(7, "slow", "double", r#"{"value":2"#);
    events.extend(slow.drain(..2));
    events.extend(call(1, "fast", "double", r#"{"value":7}"#));
    events.push(E::ToolCallArgumentsDelta {
        index: 7,
        delta: "1}".into(),
    });
    events.extend(slow);
    events.push(done());
    let script = Script::new("a", [events, answer()]);
    let (send, recv) = oneshot::channel();
    let host = Recorder {
        wait: Mutex::new(Some(recv)),
        release: Mutex::new(Some(send)),
        ..Recorder::default()
    };
    let mut task = Box::pin(run(turn(&script), &host));
    // If calls ever become sequential, fail instead of waiting forever for
    // the second call to release the first.
    let outcome = match poll!(&mut task) {
        std::task::Poll::Pending => poll!(&mut task),
        ready @ std::task::Poll::Ready(_) => ready,
    };
    assert!(outcome.is_ready());
    let std::task::Poll::Ready(Ok(result)) = outcome else {
        unreachable!()
    };
    assert_eq!(*host.executions.lock().unwrap(), ["fast", "slow"]);
    assert!(
        matches!(&result.messages[2],ChatMessage::Tool{tool_call_id,content} if tool_call_id=="slow" && content.contains("21"))
    );
    assert!(
        matches!(&result.messages[3],ChatMessage::Tool{tool_call_id,..} if tool_call_id=="fast")
    );
}

#[tokio::test]
async fn full_registry_keeps_only_wire_fields_and_reuses_validated_schemas() {
    let script = Script::new("a", [invoke("call"), answer()]);
    let mut request = turn(&script);
    let parameters = request.tools[0]["parameters"].clone();
    let alternate = json!({"type":"object", "properties":{"path":{"type":"string"}}});
    request.tools = vec![
        json!({"type":"function","function":{
            "name":"double","parameters":parameters,"input_schema":alternate,
            "strict":true, "private":"not for the provider"
        }}),
        json!({"name":"open","description":"Open","input_schema":alternate,"source":"private"}),
    ];
    let expected = [
        json!({"name":"double","description":"","parameters":parameters,"strict":true}),
        json!({"name":"open","description":"Open","parameters":alternate}),
    ];
    let host = Recorder::default();
    run(request, &host).await.unwrap();
    assert_eq!(*host.executions.lock().unwrap(), ["call"]);
    let requests = script.requests.lock().unwrap();
    assert_eq!(requests[0].1, expected);
    assert_eq!(requests[1].1, expected);
}

#[tokio::test]
async fn denied_repaired_and_invalid_tools_never_execute() {
    let mut events = call(0, "denied", "functions_double_1", r#"{"value":21,}"#);
    events.extend(call(1, "missing", "double", "{}"));
    events.extend(call(2, "malformed", "double", "not json"));
    events.extend(call(3, "hidden", "secret", "{}"));
    events.push(done());
    let script = Script::new("a", [events, answer()]);
    let host = Recorder {
        denied: Some("denied".into()),
        ..Recorder::default()
    };
    let mut turn = turn(&script);
    turn.limits.max_auto_continues = 0;
    turn.tools.push(json!({"name":"secret"}));
    turn.controls.active_tools = Some(vec!["double".into()]);
    run(turn, &host).await.unwrap();
    let approved = host.approvals.lock().unwrap();
    assert_eq!(approved.len(), 1);
    assert_eq!(approved[0].name, "double");
    assert!(approved[0].argument_diagnostic.is_some());
    assert!(host.executions.lock().unwrap().is_empty());
    assert_eq!(
        host.events
            .lock()
            .unwrap()
            .iter()
            .filter(|event| matches!(event, RunnerEvent::ToolCallRejected { .. }))
            .count(),
        4
    );
}

#[tokio::test]
async fn cancellation_drops_pending_tool_and_emits_one_terminal_event() {
    let script = Script::new("a", [invoke("slow")]);
    let (cancel, stopped) = oneshot::channel();
    let (send, recv) = oneshot::channel();
    let host = Recorder {
        wait: Mutex::new(Some(recv)),
        cancellation: Mutex::new(Some(stopped)),
        ..Recorder::default()
    };
    let mut task = Box::pin(run(turn(&script), &host));
    assert!(poll!(&mut task).is_pending());
    cancel.send(()).unwrap();
    assert!(matches!(task.await, Err(Error::Cancelled)));
    assert!(send.is_canceled());
    let events = host.events.lock().unwrap();
    assert!(matches!(
        events.last(),
        Some(RunnerEvent::Finished(Err(Error::Cancelled)))
    ));
    assert!(
        !events
            .iter()
            .any(|event| matches!(event, RunnerEvent::FinalText(_)))
    );
}

#[tokio::test]
async fn lazy_search_activates_only_for_later_iterations() {
    let mut search = call(1, "search", "tool_search", r#"{"name":"double"}"#);
    search.extend(call(3, "early", "double", r#"{"value":1}"#));
    search.push(done());
    let script = Script::new("a", [search, invoke("later"), answer()]);
    let host = Recorder::default();
    let mut turn = turn(&script);
    turn.registry_mode = ToolRegistryMode::Lazy;
    turn.limits.max_auto_continues = 0;
    run(turn, &host).await.unwrap();
    assert_eq!(*host.executions.lock().unwrap(), ["later"]);
    let requests = script.requests.lock().unwrap();
    assert_eq!(requests[0].1[0]["name"], "tool_search");
    assert!(!requests[0].1.iter().any(|s| s["name"] == "double"));
    assert!(requests[1].1.iter().any(|s| s["name"] == "double"));
}

#[tokio::test]
async fn text_xml_recovery_and_background_completion_share_approval_without_fake_deltas() {
    let script = Script::new("a", []);
    script.complete_next(
        r#"<function_call>{"name":"double","arguments":{"value":21}}</function_call>"#,
    );
    script.complete_next("the final answer");
    let mut turn = turn(&script);
    turn.delivery = Delivery::Complete;
    turn.tool_mode = ToolMode::Text;
    let host = Recorder::default();
    let result = run(turn, &host).await.unwrap();
    assert_eq!(result.text, "the final answer");
    assert_eq!(result.usage.input_tokens, 22);
    assert_eq!(host.executions.lock().unwrap().len(), 1);
    assert!(
        !host
            .events
            .lock()
            .unwrap()
            .iter()
            .any(|event| matches!(event, RunnerEvent::TextDelta(_)))
    );
}

#[tokio::test]
async fn context_recovery_preserves_the_live_prompt_and_private_history() {
    for mode in [
        CompactionMode::Deterministic,
        CompactionMode::RecencyPreserving,
        CompactionMode::Structured,
        CompactionMode::LlmReplace,
    ] {
        let script = Script::new("a", [
            vec![E::Error(ModelError::ContextLengthExceeded)],
            answer(),
        ]);
        script.complete_next("summary");
        let mut turn = turn(&script);
        turn.compaction.mode = mode;
        let mut history = vec![ChatMessage::system("policy")];
        history.extend((0..45).map(|_| ChatMessage::user("a".repeat(4000))));
        history.append(&mut turn.messages);
        turn.messages = history;
        let original_len = turn.messages.len();
        let result = run(turn, &Recorder::default()).await.unwrap();
        assert_eq!(result.messages.len(), original_len + 1);
        let requests = script.requests.lock().unwrap();
        let last = &requests.last().unwrap().0;
        assert!(last.len() < original_len);
        assert!(matches!(last.first(),Some(ChatMessage::System{content}) if content=="policy"));
        assert_eq!(
            last.last().unwrap().to_openai_value()["content"],
            "double 21"
        );
        let summarized = matches!(
            mode,
            CompactionMode::Structured | CompactionMode::LlmReplace
        );
        assert_eq!(
            result.usage.input_tokens,
            if summarized {
                16
            } else {
                5
            }
        );
    }
}

#[tokio::test]
async fn done_ends_the_turn_before_or_after_a_continuation_nudge() {
    for (pause, marker) in [(None, "DONE"), (Some("not done"), "done")] {
        let mut replies = vec![invoke("1")];
        if let Some(text) = pause {
            replies.push(vec![E::Delta(text.into()), done()]);
        }
        replies.push(vec![E::Delta(marker.into()), done()]);
        let script = Script::new("a", replies);
        let mut input = turn(&script);
        input.limits.auto_continue_min_tool_calls = 1;
        let host = Recorder::default();
        let result = run(input, &host).await.unwrap();

        assert_eq!(result.text, marker);
        assert_eq!(result.tool_calls_made, 1);
        let nudges = host
            .events
            .lock()
            .unwrap()
            .iter()
            .filter(|e| matches!(e, RunnerEvent::AutoContinue { .. }))
            .count();
        assert_eq!(nudges, usize::from(pause.is_some()));
        assert_eq!(script.requests.lock().unwrap().len(), 2 + nudges);
    }
}

#[tokio::test]
async fn stripped_tools_cannot_execute_and_auto_continue_respects_budget() {
    let invalid = |id: &str| {
        let mut events = call(1, id, "double", "{}");
        events.push(done());
        events
    };
    let script = Script::new("a", [
        invalid("1"),
        invalid("2"),
        invalid("3"),
        invoke("4"),
        answer(),
    ]);
    let host = Recorder::default();
    let mut input = turn(&script);
    input.limits.max_auto_continues = 0;
    run(input, &host).await.unwrap();
    assert!(host.executions.lock().unwrap().is_empty());
    assert!(script.requests.lock().unwrap()[3].1.is_empty());
    let stages: Vec<_> = host
        .events
        .lock()
        .unwrap()
        .iter()
        .filter_map(|event| {
            if let RunnerEvent::LoopInterventionFired { stage, .. } = event {
                Some(*stage)
            } else {
                None
            }
        })
        .collect();
    assert_eq!(stages, [1, 2]);

    let script = Script::new("a", [invoke("1"), vec![done()], answer()]);
    let mut input = turn(&script);
    input.limits.auto_continue_min_tool_calls = 1;
    input.limits.max_iterations = 3;
    assert_eq!(run(input, &host).await.unwrap().text, "all done");
    assert!(
        host.events
            .lock()
            .unwrap()
            .iter()
            .any(|e| matches!(e, RunnerEvent::AutoContinue { iteration: 2, .. }))
    );
}

#[tokio::test]
async fn compaction_is_reused_after_tool_output_and_does_not_overwrite_history() {
    let script = Script::new("a", [
        vec![E::Error(ModelError::ContextLengthExceeded)],
        invoke("1"),
        answer(),
    ]);
    script.complete_next("private note");
    let mut input = turn(&script);
    input.messages.insert(0, ChatMessage::user("old"));
    input.compaction.mode = CompactionMode::LlmReplace;
    let result = run(input, &Recorder::default()).await.unwrap();
    assert_eq!(result.messages[0].to_openai_value()["content"], "old");
    let requests = script.requests.lock().unwrap();
    let last = &requests.last().unwrap().0;
    assert!(
        matches!(&last[0], ChatMessage::User { .. })
            && last[0].to_openai_value()["content"]
                .as_str()
                .unwrap()
                .contains("private note")
    );
    assert!(matches!(last.last(), Some(ChatMessage::Tool { .. })));
}

#[tokio::test]
async fn ordered_results_precede_the_latest_authorized_image() {
    let script = Script::new("vision", [invoke("image1"), invoke("image2"), answer()]);
    let result = run(turn(&script), &Recorder::default()).await.unwrap();
    let images: Vec<_> = result
        .messages
        .iter()
        .filter_map(|message| {
            if let ChatMessage::User {
                content: moonkit_llm::UserContent::Multimodal(parts),
                ..
            } = message
            {
                return Some(parts);
            }
            None
        })
        .collect();
    assert_eq!(images.len(), 1);
    assert!(matches!(&images[0][1],moonkit_llm::ContentPart::Image{data,..} if data=="image2"));
    assert!(
        matches!(&result.messages[4],ChatMessage::Tool{tool_call_id,..} if tool_call_id=="image2")
    );
}

#[tokio::test]
async fn old_attachments_can_be_omitted_without_deleting_private_history() {
    let script = Script::new("vision", [answer()]);
    let image = || moonkit_llm::ContentPart::Image {
        media_type: "image/png".into(),
        data: "eA==".into(),
    };
    let mut input = turn(&script);
    input.messages = vec![
        ChatMessage::user_multimodal(vec![image()]),
        ChatMessage::user_multimodal((0..16).map(|_| image()).collect()),
    ];
    let result = run(input, &Recorder::default()).await.unwrap();
    assert_eq!(
        result.messages[0].to_openai_value()["content"][0]["type"],
        "image_url"
    );
    assert_eq!(
        script.requests.lock().unwrap()[0].0[0].to_openai_value()["content"][0]["type"],
        "text"
    );
}

#[tokio::test]
async fn tool_timeout_returns_an_error_to_the_model_and_a_turn_timeout_stops_before_dispatch() {
    let host = Recorder::default();
    let script = Script::new("a", [invoke("slow"), answer()]);
    let mut input = turn(&script);
    input.limits.tool_timeout = Some(Duration::from_secs(1));
    run(input, &host).await.unwrap();
    assert!(
        matches!(script.requests.lock().unwrap()[1].0.last(),Some(ChatMessage::Tool{content,..}) if content.contains("timed out"))
    );
    let mut input = turn(&script);
    input.limits.timeout = Some(Duration::from_secs(1));
    assert!(matches!(run(input, &host).await, Err(Error::Timeout)));
    assert!(host.executions.lock().unwrap().is_empty());
}

#[tokio::test]
async fn explicit_shell_fallback_requires_visible_exec_and_host_approval() {
    for enabled in [true, false] {
        let script = Script::new("a", [answer(), answer()]);
        let mut input = Turn::new(script, vec![ChatMessage::user("/sh pwd")]);
        input
            .tools
            .push(json!({"name":"exec","parameters":{"type":"object","required":["command"]}}));
        if !enabled {
            input.tool_mode = ToolMode::Off;
        }
        let host = Recorder::default();
        run(input, &host).await.unwrap();
        let approvals = host.approvals.lock().unwrap();
        assert_eq!(approvals.len(), usize::from(enabled));
        if enabled {
            assert_eq!(approvals[0].arguments["command"], "pwd");
        }
    }
}

#[derive(Default)]
struct Policy {
    actions: Mutex<Vec<&'static str>>,
}

#[async_trait]
impl Host for Policy {
    fn event(&self, event: RunnerEvent) {
        if matches!(event, RunnerEvent::Finished(_)) {
            self.actions.lock().unwrap().push("finished");
        }
    }

    async fn sleep(&self, _: Duration) {
        unreachable!()
    }

    async fn before_agent_start(&self, messages: &mut Vec<ChatMessage>) -> Result<()> {
        messages.insert(0, ChatMessage::system("host policy"));
        self.actions.lock().unwrap().push("agent");
        Ok(())
    }

    async fn before_llm_call(
        &self,
        _: &ProviderIdentity,
        messages: &mut Vec<ChatMessage>,
        _: &[Value],
    ) -> Result<()> {
        self.actions.lock().unwrap().push("before");
        messages.insert(0, ChatMessage::system("live memory"));
        Ok(())
    }

    async fn after_llm_call(
        &self,
        _: &ProviderIdentity,
        response: &CompletionResponse,
    ) -> Result<()> {
        self.actions.lock().unwrap().push("after");
        if response.tool_calls.iter().any(|c| c.id == "blocked") {
            return Err(Error::Blocked("dispatch".into()));
        }
        Ok(())
    }

    async fn approve(&self, _: &ToolCall) -> Approval {
        self.actions.lock().unwrap().push("approve");
        Approval::Allow
    }

    async fn execute(&self, _: &ToolCall) -> ToolOutcome {
        self.actions.lock().unwrap().push("execute");
        ToolOutcome::Success(json!({"value":42}))
    }

    async fn steer(&self) -> Vec<String> {
        self.actions.lock().unwrap().push("steer");
        vec!["stop now".into()]
    }
}

#[tokio::test]
async fn hooks_apply_once_to_each_request_and_can_block_before_dispatch() {
    let script = Script::new("a", [invoke("allowed"), invoke("blocked")]);
    let host = Policy::default();
    assert!(matches!(
        run(turn(&script), &host).await,
        Err(Error::Blocked(_))
    ));
    assert_eq!(*host.actions.lock().unwrap(), [
        "agent", "before", "after", "approve", "execute", "steer", "before", "after", "finished"
    ]);
    let requests = script.requests.lock().unwrap();
    let messages = &requests[1].0;
    assert!(matches!(&messages[0], ChatMessage::System{content} if content=="live memory"));
    assert!(matches!(&messages[1], ChatMessage::System{content} if content=="host policy"));
    assert_eq!(
        messages.last().unwrap().to_openai_value()["content"],
        "stop now"
    );
}

#[tokio::test]
async fn rejected_requests_are_terminal_and_raw_provider_diagnostics_are_discarded() {
    let script = Script::new("a", [vec![
        E::ProviderRaw(json!({"sensitive":"do not publish"})),
        E::Error(ModelError::InvalidRequest("bad input".into())),
    ]]);
    let host = Recorder::default();
    let mut input = turn(&script);
    input.fallbacks.push(Script::new("b", []));
    assert!(matches!(
        run(input, &host).await,
        Err(Error::Interrupted(ModelError::InvalidRequest(_)))
    ));
    let events = host.events.lock().unwrap();
    assert!(!format!("{events:?}").contains("do not publish"));
    assert!(
        events
            .iter()
            .any(|e| matches!(e, RunnerEvent::RequestTiming {
                raw_events: 1,
                first_delta: None,
                ..
            }))
    );
    assert_eq!(
        events
            .iter()
            .filter(|e| matches!(
                e,
                RunnerEvent::Attempt(moonkit_llm::ProviderAttemptEvent::Failed { .. })
            ))
            .count(),
        1
    );
}

#[path = "turn/hooks.rs"]
mod hooks;
#[path = "turn/log.rs"]
mod log;

#[path = "turn/delegation.rs"]
mod delegation;
#[path = "turn/memory.rs"]
mod memory;

#[path = "turn/partial.rs"]
mod partial;
#[path = "turn/resume.rs"]
mod resume;
#[path = "turn/retry.rs"]
mod retry;

#[path = "turn/chain.rs"]
mod chain;

#[path = "turn/backpressure.rs"]
mod backpressure;

#[path = "turn/lazy.rs"]
mod lazy;

#[tokio::test]
async fn reasoning_with_attributes_is_private_at_every_stream_boundary() {
    for whitespace in [" ", "\n", "\t", "\r\n"] {
        let text = format!("<analysis{whitespace}id=\"x\">private</analysis>visible");
        for split in 0..=text.len() {
            let (first, last) = text.split_at(split);
            let script = Script::new("a", [vec![
                E::Delta(first.into()),
                E::Delta(last.into()),
                done(),
            ]]);
            let host = Recorder::default();
            let result = run(turn(&script), &host).await.unwrap();
            assert_eq!(result.text, "visible", "{split} {text:?}");
            let events = host.events.lock().unwrap();
            let mut visible = String::new();
            let mut reasoning = String::new();
            for event in events.iter() {
                if let RunnerEvent::TextDelta(s) = event {
                    visible.push_str(s);
                }
                if let RunnerEvent::ThinkingText(s) = event {
                    reasoning.push_str(s);
                }
            }
            assert_eq!(
                (visible.as_str(), reasoning.as_str()),
                ("visible", "private"),
                "{split} {text:?}"
            );
        }
    }
}
