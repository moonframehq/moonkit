//! Exercise the same lifecycle through both runner entry paths.
use {
    super::*,
    moonkit_harness::{AgentRunResult, ToolExecution, ToolHookAction},
};

#[derive(Default)]
struct Hooks {
    trace: Mutex<Vec<String>>,
    envelopes: Mutex<Vec<Value>>,
    release: Mutex<Option<oneshot::Receiver<()>>>,
    cancel: Mutex<Option<oneshot::Receiver<()>>>,
}

impl Hooks {
    fn record(&self, step: &str, id: &str) {
        self.trace.lock().unwrap().push(format!("{step} {id}"));
    }

    fn steps(&self) -> Vec<String> {
        self.trace.lock().unwrap().clone()
    }
}

#[async_trait]
impl Host for Hooks {
    fn event(&self, event: RunnerEvent) {
        if let RunnerEvent::ToolCallStart { id, .. } = &event {
            self.record("start", id);
        }
        if let RunnerEvent::ToolCallEnd { id, success, .. } = &event {
            self.record(
                if *success {
                    "end"
                } else {
                    "failed"
                },
                id,
            );
        }
        if let RunnerEvent::ToolCallRejected { id, .. } = &event {
            self.record("reject", id);
        }
        if let RunnerEvent::Finished(status) = event {
            self.record(
                "finished",
                if status.is_ok() {
                    "ok"
                } else {
                    "err"
                },
            );
        }
    }

    async fn cancelled(&self) {
        let cancel = self.cancel.lock().unwrap().take();
        if let Some(cancel) = cancel {
            cancel.await.unwrap();
            return;
        }
        std::future::pending().await
    }

    async fn sleep(&self, _: Duration) {}

    async fn before_tool_call(&self, call: &ToolCall) -> ToolHookAction {
        self.record("before", &call.id);
        assert_eq!(call.arguments, json!({"value":21}));
        match call.id.as_str() {
            "block" => ToolHookAction::Block("not allowed".into()),
            "invalid" => ToolHookAction::ModifyPayload(json!({"value":"private-invalid"})),
            "rewrite" => ToolHookAction::ModifyPayload(json!({"value":"25"})),
            "pause_before" => std::future::pending().await,
            _ => ToolHookAction::Continue,
        }
    }

    async fn approve(&self, call: &ToolCall) -> Approval {
        self.record("approve", &call.id);
        if call.id == "rewrite" {
            assert_eq!(call.arguments, json!({"value":25}));
        }
        if call.id == "deny" {
            return Approval::Deny("declined".into());
        }
        Approval::Allow
    }

    async fn execute(&self, call: &ToolCall) -> ToolOutcome {
        self.record("execute", &call.id);
        if call.id == "slow" {
            let release = self.release.lock().unwrap().take().unwrap();
            release.await.unwrap();
        }
        match call.id.as_str() {
            "rewrite" => {
                assert_eq!(call.arguments, json!({"value":25}));
                ToolOutcome::Success(json!({"product":50}))
            },
            "blob1" | "blob2" => ToolOutcome::Failure(format!(
                "oops {} {} tail-marker",
                "aa".repeat(128),
                "word ".repeat(128)
            )),
            "large1" | "large2" | "large3" => {
                ToolOutcome::Success(Value::String("v".repeat(6 * 1024 * 1024)))
            },
            "logical" => ToolOutcome::Success(json!({"success":false,"why":"raw"})),
            "error" | "error2" => ToolOutcome::Failure("raw error".into()),
            "image" => ToolOutcome::Image {
                media_type: "image/png".into(),
                data: "eA==".into(),
            },
            _ => ToolOutcome::Success(json!(call.id)),
        }
    }

    async fn after_tool_call(&self, call: &ToolCall, execution: ToolExecution<'_>) {
        match execution {
            ToolExecution::Success(value) => {
                if call.id == "rewrite" {
                    assert_eq!(call.arguments, json!({"value":25}));
                    assert_eq!(value, &json!({"product":50}));
                }
                self.record("after", &call.id);
            },
            ToolExecution::LogicalFailure(value) => {
                assert_eq!(value["why"], "raw");
                self.record("logical", &call.id);
            },
            ToolExecution::Error(message) => {
                assert!(
                    matches!(message, "raw error" | "Tool timed out")
                        || message.starts_with("oops ")
                );
                self.record("error", &call.id);
            },
        }
        if call.id == "pause_after" {
            std::future::pending::<()>().await;
        }
    }

    async fn tool_result_persist(&self, call: &ToolCall, result: &Value) -> ToolHookAction {
        self.record("persist", &call.id);
        self.envelopes.lock().unwrap().push(result.clone());
        match call.id.as_str() {
            "rewrite" => {
                assert_eq!(call.arguments["value"], 21);
                assert_eq!(result, &json!({"result":{"product":50}}));
                ToolHookAction::ModifyPayload(json!({"result":"replacement"}))
            },
            "error" | "error2" | "image" => ToolHookAction::Block("redacted".into()),
            "pause_persist" => std::future::pending().await,
            _ => ToolHookAction::Continue,
        }
    }

    async fn agent_end(&self, result: &AgentRunResult) {
        self.record(
            "agent",
            &format!(
                "{} {} {}",
                result.iterations, result.tool_calls_made, result.text
            ),
        );
    }
}

fn batch(ids: &[&str]) -> Vec<E> {
    let mut events = Vec::new();
    for (index, id) in ids.iter().enumerate() {
        let args = if *id == "schema" {
            "{}"
        } else {
            r#"{"value":21}"#
        };
        events.extend(call(index, id, "double", args));
    }
    events.push(done());
    events
}

#[tokio::test]
async fn hooks_revalidate_rewritten_actions_keep_history_private_and_report_clean_totals() {
    for mode in [Delivery::Complete, Delivery::Stream] {
        let script = Script::new("a", [invoke("rewrite"), vec![
            E::Delta("  clean  ".into()),
            done(),
        ]]);
        script
            .completions
            .lock()
            .unwrap()
            .push_back(Ok(CompletionResponse {
                tool_calls: vec![ToolCall {
                    id: "rewrite".into(),
                    name: "double".into(),
                    arguments: json!({"value":21}),
                    metadata: None,
                    argument_diagnostic: None,
                }],
                ..Default::default()
            }));
        script.complete_next("  clean  ");
        let host = Hooks::default();
        let mut input = turn(&script);
        input.delivery = mode;
        let result = run(input, &host).await.unwrap();
        assert_eq!(host.steps(), [
            "before rewrite",
            "approve rewrite",
            "start rewrite",
            "execute rewrite",
            "after rewrite",
            "end rewrite",
            "persist rewrite",
            "agent 2 1 clean",
            "finished ok"
        ]);
        let request = &script.requests.lock().unwrap()[1].0;
        assert!(
            matches!(&request[1],ChatMessage::Assistant{tool_calls,..} if tool_calls[0].arguments["value"]==21)
        );
        assert_eq!(request[2], result.messages[2]);
        assert!(
            matches!(&request[2],ChatMessage::Tool{content,..} if content==r#"{"result":"replacement"}"#)
        );
    }
}

#[tokio::test]
async fn preflight_block_bad_rewrite_and_permission_denial_persist_without_after() {
    let script = Script::new("a", [
        batch(&["schema", "block", "invalid", "deny"]),
        answer(),
    ]);
    let host = Hooks::default();
    let mut input = turn(&script);
    input.limits.max_auto_continues = 0;
    let result = run(input, &host).await.unwrap();
    assert_eq!(host.steps(), [
        "before block",
        "before invalid",
        "before deny",
        "approve deny",
        "reject schema",
        "persist schema",
        "reject block",
        "persist block",
        "reject invalid",
        "persist invalid",
        "reject deny",
        "persist deny",
        "agent 2 4 all done",
        "finished ok"
    ]);
    let payloads = host.envelopes.lock().unwrap();
    assert!(payloads.iter().all(|p| p["error"].is_string()));
    assert_eq!(payloads[1]["error"], "blocked by hook: not allowed");
    assert_eq!(payloads[3]["error"], "declined");
    assert!(!format!("{:?}", result.messages).contains("private-invalid"));
}

#[tokio::test]
async fn parallel_after_runs_on_completion_and_persistence_waits_for_the_batch_in_call_order() {
    let script = Script::new("a", [batch(&["slow", "fast"]), answer()]);
    let (release, wait) = oneshot::channel();
    let host = Hooks {
        release: Mutex::new(Some(wait)),
        ..Default::default()
    };
    let mut run = Box::pin(run(turn(&script), &host));
    assert!(poll!(&mut run).is_pending());
    assert_eq!(host.steps(), [
        "before slow",
        "approve slow",
        "start slow",
        "execute slow",
        "before fast",
        "approve fast",
        "start fast",
        "execute fast",
        "after fast",
    ]);
    release.send(()).unwrap();
    run.await.unwrap();
    assert_eq!(&host.steps()[9..], [
        "after slow",
        "end slow",
        "persist slow",
        "end fast",
        "persist fast",
        "agent 2 2 all done",
        "finished ok"
    ]);
    assert_eq!(*host.envelopes.lock().unwrap(), [
        json!({"result":"slow"}),
        json!({"result":"fast"})
    ]);
}

#[tokio::test]
async fn persist_sees_logical_and_execution_failure_shapes_and_redacts_interventions() {
    let script = Script::new("a", [batch(&["logical", "error", "error2"]), answer()]);
    let host = Hooks::default();
    let mut input = turn(&script);
    input.limits.max_auto_continues = 0;
    let result = run(input, &host).await.unwrap();
    assert_eq!(
        host.envelopes.lock().unwrap()[0],
        json!({"result":{"success":false,"why":"raw"}})
    );
    assert_eq!(
        host.envelopes.lock().unwrap()[1],
        json!({"error":"raw error"})
    );
    assert!(host.steps().contains(&"logical logical".into()));
    assert!(host.steps().contains(&"error error".into()));
    let history = format!("{:?}", result.messages);
    assert!(history.contains("blocked by hook: redacted"));
    assert!(history.contains("LOOP DETECTED"));
    assert!(!history.contains("raw error"));
    assert!(!format!("{:?}", script.requests.lock().unwrap()).contains("raw error"));
}

#[tokio::test]
async fn persistence_block_suppresses_a_separate_image_attachment() {
    let script = Script::new("vision", [invoke("image"), answer()]);
    let host = Hooks::default();
    let result = run(turn(&script), &host).await.unwrap();
    assert!(
        !result
            .messages
            .iter()
            .any(|m| matches!(m, ChatMessage::User {
                content: moonkit_llm::UserContent::Multimodal(_),
                ..
            }))
    );
    assert!(
        matches!(&result.messages[2],ChatMessage::Tool{content,..} if content.contains("blocked by hook"))
    );
}

#[tokio::test]
async fn timeout_is_an_execution_error_and_a_later_model_failure_never_fires_agent_end() {
    let script = Script::new("a", [invoke("slow"), vec![E::Error(
        ModelError::Authentication,
    )]]);
    let mut input = turn(&script);
    input.limits.tool_timeout = Some(Duration::from_secs(1));
    let host = Hooks::default();
    assert!(matches!(
        run(input, &host).await,
        Err(Error::Provider(ModelError::Authentication))
    ));
    assert_eq!(host.steps(), [
        "before slow",
        "approve slow",
        "start slow",
        "error slow",
        "failed slow",
        "persist slow",
        "finished err"
    ]);
    assert_eq!(*host.envelopes.lock().unwrap(), [
        json!({"error":"Tool timed out"})
    ]);
}

#[tokio::test]
async fn cancellation_drops_in_flight_hooks_and_tools_without_synthesizing_completion() {
    for (id, last) in [
        ("pause_before", "before pause_before"),
        ("slow", "execute slow"),
        ("pause_after", "after pause_after"),
        ("pause_persist", "persist pause_persist"),
    ] {
        let script = Script::new("a", [invoke(id)]);
        let (cancel, stop) = oneshot::channel();
        let (_send, wait) = oneshot::channel();
        let host = Hooks {
            cancel: Mutex::new(Some(stop)),
            release: Mutex::new(Some(wait)),
            ..Default::default()
        };
        let mut task = Box::pin(run(turn(&script), &host));
        assert!(poll!(&mut task).is_pending());
        let mut trace = host.steps();
        assert_eq!(trace.last().unwrap(), last);
        cancel.send(()).unwrap();
        assert!(matches!(task.await, Err(Error::Cancelled)));
        trace.push("finished err".into());
        assert_eq!(host.steps(), trace);
    }
}

#[tokio::test]
async fn plain_success_fires_agent_end_and_empty_stream_does_not() {
    let host = Hooks::default();
    let script = Script::new("a", [answer()]);
    run(Turn::new(script, vec![ChatMessage::user("start")]), &host)
        .await
        .unwrap();
    assert_eq!(host.steps(), ["agent 1 0 all done", "finished ok"]);
    let host = Hooks::default();
    let script = Script::new("a", [vec![done()]]);
    let mut input = turn(&script);
    input.limits.max_server_retries = 0;
    assert!(matches!(
        run(input, &host).await,
        Err(Error::Interrupted(ModelError::EmptyStream))
    ));
    assert_eq!(host.steps(), ["finished err"]);
}

#[tokio::test]
async fn loop_prompt_cannot_restore_truncated_errors_or_blobs() {
    let script = Script::new("a", [batch(&["blob1", "blob2"]), answer()]);
    let host = Hooks::default();
    let mut input = turn(&script);
    input.limits.max_tool_result_bytes = 100;
    input.limits.max_auto_continues = 0;
    let result = run(input, &host).await.unwrap();
    let history = format!("{:?}", result.messages);
    assert!(history.contains("LOOP DETECTED"));
    assert!(!history.contains("tail-marker"));
    assert!(!history.contains(&"aa".repeat(128)));
}

#[tokio::test]
async fn aggregate_staging_limit_interrupts_before_persistence() {
    let script = Script::new("a", [
        batch(&["large1", "large2", "large3", "slow"]),
        answer(),
    ]);
    let (_release, wait) = oneshot::channel();
    let host = Hooks {
        release: Mutex::new(Some(wait)),
        ..Default::default()
    };
    let mut input = turn(&script);
    input.limits.max_parallel_tools = 2;
    let mut future = Box::pin(run(input, &host));
    assert!(matches!(
        poll!(&mut future),
        std::task::Poll::Ready(Err(Error::Interrupted(ModelError::Protocol(_))))
    ));
    assert!(host.envelopes.lock().unwrap().is_empty());
}
