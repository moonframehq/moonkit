use {
    super::*,
    moonkit_llm::{AgentToolControls, ProviderAttemptEvent},
    std::time::Instant,
};

// All endpoints share the same public model ID. Some also share a name.
struct Endpoint {
    script: Arc<Script>,
    scope: &'static str,
    mode: Option<ToolMode>,
    native: bool,
    sessions: Mutex<Vec<Option<String>>>,
}

impl Endpoint {
    fn new(script: &Arc<Script>, scope: &'static str) -> Self {
        Self {
            script: script.clone(),
            scope,
            mode: None,
            native: true,
            sessions: Mutex::default(),
        }
    }
}

#[async_trait]
impl LlmProvider for Endpoint {
    fn id(&self) -> &str {
        self.script.id()
    }

    fn name(&self) -> &str {
        self.script.name()
    }

    fn history_scope(&self) -> Option<String> {
        Some(self.scope.into())
    }

    fn supports_tools(&self) -> bool {
        self.native
    }

    fn tool_mode(&self) -> Option<ToolMode> {
        self.mode
    }

    fn supports_vision(&self) -> bool {
        self.script.supports_vision()
    }

    async fn complete(
        &self,
        messages: &[ChatMessage],
        tools: &[Value],
    ) -> moonkit_llm::Result<CompletionResponse> {
        self.script.complete(messages, tools).await
    }

    async fn complete_with_options(
        &self,
        messages: &[ChatMessage],
        tools: &[Value],
        controls: &AgentToolControls,
    ) -> moonkit_llm::Result<CompletionResponse> {
        self.sessions
            .lock()
            .unwrap()
            .push(controls.session_key.clone());
        self.script
            .complete_with_options(messages, tools, controls)
            .await
    }

    fn stream(&self, messages: Vec<ChatMessage>) -> EventStream<'_> {
        self.script.stream(messages)
    }

    fn stream_with_tools_and_options(
        &self,
        messages: Vec<ChatMessage>,
        tools: Vec<Value>,
        controls: AgentToolControls,
    ) -> EventStream<'_> {
        self.sessions
            .lock()
            .unwrap()
            .push(controls.session_key.clone());
        self.script
            .stream_with_tools_and_options(messages, tools, controls)
    }
}

fn limit(delay: Duration) -> ModelError {
    ModelError::RateLimited {
        retry_after: Some(delay),
    }
}
fn reject() -> Vec<E> {
    vec![E::Error(ModelError::Authentication)]
}
fn signed(id: &str) -> Vec<E> {
    let mut events = invoke(id);
    if let E::ToolCallStart { metadata, .. } = &mut events[0] {
        *metadata = Some(serde_json::Map::from_iter([(
            "thought_signature".into(),
            json!(format!("signature-{id}")),
        )]));
    }
    events.insert(0, E::ReasoningDelta(format!("thought-{id}")));
    events
}

struct Clock {
    at: Instant,
}

#[async_trait]
impl Host for Clock {
    fn now(&self) -> Instant {
        self.at
    }

    async fn sleep(&self, _: Duration) {
        unreachable!("unexpected retry")
    }

    fn event(&self, _: RunnerEvent) {}
}

#[tokio::test]
async fn explicit_cooldown_survives_fallback_and_expires_per_scope_and_profile() {
    for delivery in [Delivery::Stream, Delivery::Complete] {
        let delay = Duration::from_secs(180);
        let first = Script::new("shared", [vec![E::Error(limit(delay))], answer(), answer()]);
        first
            .completions
            .lock()
            .unwrap()
            .push_back(Err(limit(delay)));
        first.complete_next("independent profile");
        first.complete_next("after cooldown");
        let second = Script::new("shared", [answer()]);
        second.complete_next("other endpoint");
        let shared = moonkit_harness::CircuitBreakers::default();
        let mut host = Clock {
            at: Recorder::default().now(),
        };
        let input = || {
            let mut input = turn(&first);
            input.provider = Arc::new(Endpoint::new(&first, "a"));
            input.circuits = shared.clone();
            input.delivery = delivery;
            input.controls.session_key = Some("private".into());
            input
        };
        let mut chain = input();
        let backup = Arc::new(Endpoint::new(&second, "b"));
        chain.fallbacks.push(backup.clone());
        run(chain, &host).await.unwrap();
        assert_eq!(*backup.sessions.lock().unwrap(), [None]);
        let mut independent = input();
        independent.circuits = Default::default();
        run(independent, &host).await.unwrap();
        host.at += delay - Duration::from_millis(1);
        assert!(
            matches!(run(input(),&host).await,Err(Error::Provider(ModelError::RateLimited{retry_after:Some(remaining)})) if remaining==Duration::from_millis(1))
        );
        assert_eq!(first.requests.lock().unwrap().len(), 2);
        host.at += Duration::from_millis(1);
        run(input(), &host).await.unwrap();
        assert_eq!(first.requests.lock().unwrap().len(), 3);
    }
}

#[tokio::test]
async fn retry_rounds_up_and_never_shortens_a_hint_to_fit_the_retry_limit() {
    let script = Script::new("a", [
        vec![E::Error(limit(Duration::from_micros(1500)))],
        answer(),
    ]);
    let host = Recorder::default();
    run(turn(&script), &host).await.unwrap();
    assert_eq!(*host.sleeps.lock().unwrap(), [Duration::from_millis(2)]);
    let script = Script::new("a", [vec![E::Error(limit(Duration::MAX))]]);
    let input = turn(&script);
    let circuits = input.circuits.clone();
    for _ in 0..2 {
        let mut input = turn(&script);
        input.circuits = circuits.clone();
        assert!(matches!(
            run(input, &host).await,
            Err(Error::Provider(ModelError::RateLimited { .. }))
        ));
    }
    assert_eq!(script.requests.lock().unwrap().len(), 1);
    assert_eq!(host.sleeps.lock().unwrap().len(), 1);
}

#[tokio::test]
async fn circuit_expires_after_sixty_seconds_and_all_tripped_probes_only_the_primary() {
    let mut host = Clock {
        at: Recorder::default().now(),
    };
    let first = Script::new("first", [reject(), reject(), reject(), reject(), answer()]);
    let second = Script::new("second", [reject(), reject(), reject()]);
    let third = Script::new("third", [answer()]);
    let shared = moonkit_harness::CircuitBreakers::default();
    let chain = || {
        let mut input = turn(&first);
        input.fallbacks.push(second.clone());
        input.circuits = shared.clone();
        input
    };
    for _ in 0..4 {
        assert!(matches!(
            run(chain(), &host).await,
            Err(Error::Provider(ModelError::Authentication))
        ));
    }
    assert_eq!(first.requests.lock().unwrap().len(), 4);
    assert_eq!(second.requests.lock().unwrap().len(), 3);
    host.at += Duration::from_secs(59);
    let mut input = chain();
    input.fallbacks.push(third);
    assert_eq!(run(input, &host).await.unwrap().provider.provider, "third");
    host.at += Duration::from_secs(1);
    assert_eq!(
        run(chain(), &host).await.unwrap().provider.provider,
        "first"
    );
}

fn assert_portable_pair(messages: &[ChatMessage], index: usize, original: &str) {
    let ChatMessage::Assistant {
        reasoning,
        tool_calls,
        ..
    } = &messages[index]
    else {
        unreachable!("expected assistant")
    };
    let ChatMessage::Tool { tool_call_id, .. } = &messages[index + 1] else {
        unreachable!("expected tool")
    };
    assert!(reasoning.is_none());
    assert!(tool_calls[0].metadata.is_none());
    assert!(tool_calls[0].argument_diagnostic.is_none());
    assert_ne!(tool_call_id, original);
    assert_eq!(&tool_calls[0].id, tool_call_id);
    assert_eq!(tool_calls[0].arguments["value"], 21);
}

#[tokio::test]
async fn private_history_follows_each_answering_slot_even_when_the_primary_returns() {
    for returning in [false, true] {
        let rejection = if returning {
            reject()
        } else {
            vec![E::Error(limit(Duration::from_secs(120)))]
        };
        let first = Script::new("same", [signed("private-a"), rejection, answer()]);
        let second = Script::new("same", [signed("private-b"), answer()]);
        let primary = Arc::new(Endpoint::new(&first, "a"));
        let backup = Arc::new(Endpoint::new(&second, "b"));
        let mut input = turn(&first);
        input.provider = primary.clone();
        input.fallbacks.push(backup.clone());
        input.controls.session_key = Some("primary-only".into());
        let host = Recorder::default();
        let result = run(input, &host).await.unwrap();
        assert_eq!(*host.executions.lock().unwrap(), ["private-a", "private-b"]);
        assert!(
            host.approvals
                .lock()
                .unwrap()
                .iter()
                .all(|call| call.metadata.is_none())
        );
        assert!(!host.events.lock().unwrap().iter().any(|e| matches!(
            e,
            RunnerEvent::ToolCallStart {
                metadata: Some(_),
                ..
            }
        )));
        assert!(
            primary
                .sessions
                .lock()
                .unwrap()
                .iter()
                .all(|s| s.as_deref() == Some("primary-only"))
        );
        assert!(backup.sessions.lock().unwrap().iter().all(Option::is_none));
        let a = first.requests.lock().unwrap();
        let b = second.requests.lock().unwrap();
        assert!(format!("{:?}", a[1]).contains("signature-private-a"));
        assert_portable_pair(&b[0].0, 1, "private-a");
        let (last, local, foreign, index) = if returning {
            (&a[2].0, "private-a", "private-b", 3)
        } else {
            (&b[1].0, "private-b", "private-a", 1)
        };
        assert_portable_pair(last, index, foreign);
        assert_eq!(last.as_slice(), &result.messages[..last.len()]);
        let saved = format!("{:?}", result.messages);
        assert!(!saved.contains(foreign));
        assert!(saved.contains(&format!("signature-{local}")));
        assert!(saved.contains(&format!("thought-{local}")));
    }
}

#[tokio::test]
async fn fallback_summary_and_compacted_followup_receive_only_portable_history() {
    let script = Script::new("same", [reject()]);
    let backup = Script::new("same", [
        vec![E::Error(ModelError::ContextLengthExceeded)],
        answer(),
    ]);
    backup.complete_next("shortened");
    let mut input = turn(&script);
    input.compaction.mode = CompactionMode::LlmReplace;
    input.messages.insert(0, ChatMessage::Assistant {
        content: None,
        reasoning: Some("private-reason".into()),
        tool_calls: vec![ToolCall {
            id: "private-id".into(),
            name: "double".into(),
            arguments: json!({"value":21}),
            metadata: Some(serde_json::Map::from_iter([(
                "thought_signature".into(),
                json!("private-signature"),
            )])),
            argument_diagnostic: Some(moonkit_llm::ToolCallArgumentDiagnostic {
                source: moonkit_llm::ToolCallArgumentSource::RepairedString,
                raw_len: None,
                raw_preview: Some("private-preview".into()),
                parse_error: None,
            }),
        }],
    });
    input
        .messages
        .insert(1, ChatMessage::tool("private-id", "42"));
    input.fallbacks.push(backup.clone());
    let result = run(input, &Recorder::default()).await.unwrap();
    let requests = backup.requests.lock().unwrap();
    assert_eq!(requests.len(), 3);
    assert!(!format!("{requests:?}").contains("private-"));
    assert_portable_pair(&requests[1].0, 1, "private-id");
    assert_portable_pair(&result.messages, 0, "private-id");
    assert!(format!("{:?}", requests[2]).contains("shortened"));
}

#[tokio::test]
async fn native_and_image_requests_skip_incapable_destinations_before_dispatch() {
    for delivery in [Delivery::Stream, Delivery::Complete] {
        let first = Script::new("first", [reject()]);
        first
            .completions
            .lock()
            .unwrap()
            .push_back(Err(ModelError::Authentication));
        let backup = Script::new("backup", [answer()]);
        backup.complete_next("done");
        let blocked = Script::new("incompatible", []);
        let mut input = turn(&first);
        input.delivery = delivery;
        for (mode, native) in [
            (Some(ToolMode::Off), true),
            (Some(ToolMode::Text), true),
            (None, false),
        ] {
            input.fallbacks.push(Arc::new(Endpoint {
                mode,
                native,
                ..Endpoint::new(&blocked, "bad")
            }));
        }
        input.fallbacks.push(backup.clone());
        let host = Recorder {
            blocked: Some("incompatible".into()),
            ..Default::default()
        };
        let result = run(input, &host).await.unwrap();
        assert_eq!(result.provider.provider, "backup");
        assert_eq!(backup.requests.lock().unwrap()[0].1[0]["name"], "double");

        let vision = Script::new("vision", [answer()]);
        vision.complete_next("image");
        let mut input = turn(&blocked);
        input.delivery = delivery;
        input.messages = vec![ChatMessage::user_multimodal(vec![
            moonkit_llm::ContentPart::Image {
                media_type: "image/png".into(),
                data: "eA==".into(),
            },
        ])];
        input.fallbacks.push(vision);
        assert_eq!(run(input, &host).await.unwrap().provider.provider, "vision");
        assert!(blocked.requests.lock().unwrap().is_empty());
    }
}

#[tokio::test]
async fn no_compatible_provider_returns_the_capability_error_and_off_never_widens_tools() {
    let blocked = Script::new("incompatible", []);
    let mut input = turn(&blocked);
    input.provider = Arc::new(Endpoint {
        native: false,
        ..Endpoint::new(&blocked, "a")
    });
    input.tool_mode = ToolMode::Native;
    let host = Recorder::default();
    assert!(matches!(
        run(input, &host).await,
        Err(Error::Provider(ModelError::UnsupportedTools { .. }))
    ));
    let mut input = turn(&blocked);
    input.messages = vec![ChatMessage::user_multimodal(vec![
        moonkit_llm::ContentPart::Image {
            media_type: "image/png".into(),
            data: "eA==".into(),
        },
    ])];
    assert!(matches!(
        run(input, &host).await,
        Err(Error::VisionUnsupported)
    ));
    let primary = Script::new("first", [reject()]);
    let backup = Script::new("second", [answer()]);
    let mut input = turn(&primary);
    input.provider = Arc::new(Endpoint {
        mode: Some(ToolMode::Off),
        ..Endpoint::new(&primary, "off")
    });
    input.fallbacks.push(backup.clone());
    run(input, &host).await.unwrap();
    assert!(backup.requests.lock().unwrap()[0].1.is_empty());
    assert!(primary.requests.lock().unwrap()[0].1.is_empty());
}

#[derive(Default)]
struct StopHost {
    recorder: Recorder,
    on_failure: Mutex<Option<oneshot::Sender<()>>>,
    on_response: Mutex<Option<oneshot::Sender<()>>>,
}

#[async_trait]
impl Host for StopHost {
    async fn after_llm_call(&self, _: &ProviderIdentity, _: &CompletionResponse) -> Result<()> {
        if let Some(cancel) = self.on_response.lock().unwrap().take() {
            cancel.send(()).unwrap();
        }
        Ok(())
    }

    async fn approve(&self, call: &ToolCall) -> Approval {
        self.recorder.approve(call).await
    }

    async fn execute(&self, call: &ToolCall) -> ToolOutcome {
        self.recorder.execute(call).await
    }

    async fn cancelled(&self) {
        self.recorder.cancelled().await
    }

    async fn sleep(&self, delay: Duration) {
        self.recorder.sleep(delay).await;
        std::future::pending().await
    }

    fn event(&self, event: RunnerEvent) {
        if matches!(
            event,
            RunnerEvent::Attempt(ProviderAttemptEvent::Failed { .. })
        ) && let Some(cancel) = self.on_failure.lock().unwrap().take()
        {
            cancel.send(()).unwrap();
        }
        self.recorder.event(event);
    }
}

#[tokio::test]
async fn cancellation_from_immediate_failure_stops_fallback_before_another_request() {
    for delivery in [Delivery::Stream, Delivery::Complete] {
        let first = Script::new("first", [reject()]);
        first
            .completions
            .lock()
            .unwrap()
            .push_back(Err(ModelError::Authentication));
        let backup = Script::new("backup", []);
        let mut input = turn(&first);
        input.delivery = delivery;
        input.fallbacks.push(backup.clone());
        let (sender, receiver) = oneshot::channel();
        let host = StopHost::default();
        *host.on_failure.lock().unwrap() = Some(sender);
        *host.recorder.cancellation.lock().unwrap() = Some(receiver);
        assert!(matches!(run(input, &host).await, Err(Error::Cancelled)));
        assert!(backup.requests.lock().unwrap().is_empty());
        assert!(matches!(
            host.recorder.events.lock().unwrap().last(),
            Some(RunnerEvent::Finished(Err(Error::Cancelled)))
        ));
    }
}

#[tokio::test]
async fn cancellation_during_retry_leaves_the_server_cooldown_in_place() {
    let delay = Duration::from_secs(42);
    let first = Script::new("first", [vec![E::Error(limit(delay))]]);
    let input = turn(&first);
    let circuits = input.circuits.clone();
    let (sender, receiver) = oneshot::channel();
    let host = StopHost::default();
    *host.recorder.cancellation.lock().unwrap() = Some(receiver);
    let mut active = Box::pin(run(input, &host));
    assert!(poll!(&mut active).is_pending());
    assert_eq!(*host.recorder.sleeps.lock().unwrap(), [delay]);
    sender.send(()).unwrap();
    assert!(matches!(active.await, Err(Error::Cancelled)));
    let mut next = turn(&first);
    next.circuits = circuits;
    assert!(matches!(
        run(next, &Recorder::default()).await,
        Err(Error::Provider(ModelError::RateLimited { .. }))
    ));
    assert_eq!(first.requests.lock().unwrap().len(), 1);
}

#[derive(Default)]
struct Checkpoints {
    snapshots: Mutex<Vec<Vec<ChatMessage>>>,
    blocked: bool,
}

#[async_trait]
impl Host for Checkpoints {
    async fn checkpoint(&self, messages: &[ChatMessage]) -> Result<()> {
        self.snapshots.lock().unwrap().push(messages.to_vec());
        if self.blocked {
            return Err(Error::Blocked("persistence".into()));
        }
        Ok(())
    }

    async fn steer(&self) -> Vec<String> {
        vec!["correction".into()]
    }

    async fn approve(&self, _: &ToolCall) -> Approval {
        Approval::Allow
    }

    async fn execute(&self, _: &ToolCall) -> ToolOutcome {
        ToolOutcome::Success(json!(42))
    }

    async fn sleep(&self, _: Duration) {
        unreachable!("unexpected retry")
    }

    fn event(&self, _: RunnerEvent) {}
}

#[tokio::test]
async fn checkpoint_follows_complete_tool_output_and_steering_and_can_stop_the_turn() {
    for blocked in [true, false] {
        let script = Script::new("a", [signed("private-id"), answer()]);
        let host = Checkpoints {
            blocked,
            ..Default::default()
        };
        let result = run(turn(&script), &host).await;
        let snapshots = host.snapshots.lock().unwrap();
        assert_eq!(snapshots.len(), 1);
        let history = &snapshots[0];
        assert!(format!("{history:?}").contains("signature-private-id"));
        assert!(matches!(&history[2],ChatMessage::Tool{content,..} if content.contains("42")));
        assert_eq!(history[3], ChatMessage::user("correction"));
        let requests = script.requests.lock().unwrap();
        if blocked {
            assert!(matches!(result, Err(Error::Blocked(_))));
            assert_eq!(requests.len(), 1);
        } else {
            result.unwrap();
            assert_eq!(requests[1].0, *history);
        }
    }
}

struct PauseBeforeCall {
    release: Mutex<Option<oneshot::Receiver<()>>>,
}
#[async_trait]
impl Host for PauseBeforeCall {
    fn event(&self, _: RunnerEvent) {}

    async fn sleep(&self, _: Duration) {
        unreachable!()
    }

    async fn before_llm_call(
        &self,
        _: &ProviderIdentity,
        _: &mut Vec<ChatMessage>,
        _: &[Value],
    ) -> Result<()> {
        let gate = self.release.lock().unwrap().take();
        if let Some(gate) = gate {
            gate.await.unwrap();
        }
        Ok(())
    }
}

#[tokio::test]
async fn a_concurrent_rejection_during_a_policy_check_prevents_a_stale_dispatch() {
    let first = Script::new("first", [vec![E::Error(limit(Duration::from_secs(120)))]]);
    let backup = Script::new("backup", [answer()]);
    let mut input = turn(&first);
    input.fallbacks.push(backup.clone());
    let mut other = turn(&first);
    other.circuits = input.circuits.clone();
    let (send, receive) = oneshot::channel();
    let host = PauseBeforeCall {
        release: Mutex::new(Some(receive)),
    };
    let mut paused = Box::pin(run(input, &host));
    assert!(poll!(&mut paused).is_pending());
    assert!(matches!(
        run(other, &Recorder::default()).await,
        Err(Error::Provider(ModelError::RateLimited { .. }))
    ));
    send.send(()).unwrap();
    assert_eq!(paused.await.unwrap().provider.provider, "backup");
    assert_eq!(first.requests.lock().unwrap().len(), 1);
    assert_eq!(backup.requests.lock().unwrap().len(), 1);
}

#[tokio::test]
async fn a_summary_rejection_blocks_the_compacted_request_and_survives_the_turn() {
    let first = Script::new("first", [vec![E::Error(ModelError::ContextLengthExceeded)]]);
    first
        .completions
        .lock()
        .unwrap()
        .push_back(Err(limit(Duration::from_secs(120))));
    let mut input = turn(&first);
    input.messages.insert(0, ChatMessage::user("old"));
    input.compaction.mode = CompactionMode::LlmReplace;
    let mut next = turn(&first);
    next.circuits = input.circuits.clone();
    for request in [input, next] {
        assert!(matches!(
            run(request, &Recorder::default()).await,
            Err(Error::Provider(ModelError::RateLimited { .. }))
        ));
    }
    assert_eq!(first.requests.lock().unwrap().len(), 2);
}

#[test]
fn portable_history_preserves_out_of_order_results_and_avoids_id_collisions() {
    let call = |id: &str| ToolCall {
        id: id.into(),
        name: "double".into(),
        arguments: json!({"value":21}),
        argument_diagnostic: None,
        metadata: Some(serde_json::Map::from_iter([(
            "opaque".into(),
            json!("private"),
        )])),
    };
    let mut messages = vec![
        ChatMessage::Assistant {
            content: Some("visible".into()),
            reasoning: Some("private".into()),
            tool_calls: vec![call("call_mk_0"), call("call_mk_1")],
        },
        ChatMessage::tool("call_mk_1", "second"),
        ChatMessage::tool("call_mk_0", "first"),
    ];
    moonkit_harness::portable_history(&mut messages);
    let ChatMessage::Assistant { tool_calls, .. } = &messages[0] else {
        unreachable!()
    };
    assert_ne!(tool_calls[0].id, tool_calls[1].id);
    assert_eq!(messages[1], ChatMessage::tool(&tool_calls[1].id, "second"));
    assert_eq!(messages[2], ChatMessage::tool(&tool_calls[0].id, "first"));
    let transcript = format!("{messages:?}");
    assert!(transcript.contains("visible"));
    for old in ["private", "call_mk_0", "call_mk_1"] {
        assert!(!transcript.contains(old));
    }
}

#[tokio::test]
async fn cancellation_in_a_fallback_response_hook_prevents_tool_approval_and_execution() {
    let first = Script::new("first", [reject()]);
    let second = Script::new("second", [invoke("effect")]);
    let mut input = turn(&first);
    input.fallbacks.push(second.clone());
    let (send, receive) = oneshot::channel();
    let host = StopHost::default();
    *host.recorder.cancellation.lock().unwrap() = Some(receive);
    *host.on_response.lock().unwrap() = Some(send);
    assert!(matches!(run(input, &host).await, Err(Error::Cancelled)));
    assert_eq!(second.requests.lock().unwrap().len(), 1);
    assert!(host.recorder.approvals.lock().unwrap().is_empty());
    assert!(host.recorder.executions.lock().unwrap().is_empty());
}

#[tokio::test]
async fn late_rate_limit_cools_the_destination_without_replaying_buffered_tools() {
    let mut events = call(0, "effect", "double", r#"{"value":21}"#);
    events.push(E::Error(limit(Duration::from_secs(120))));
    let first = Script::new("first", [events]);
    let backup = Script::new("backup", []);
    let mut input = turn(&first);
    input.fallbacks.push(backup.clone());
    let mut next = turn(&first);
    next.circuits = input.circuits.clone();
    let host = Recorder::default();
    assert!(matches!(
        run(input, &host).await,
        Err(Error::Interrupted(ModelError::RateLimited { .. }))
    ));
    assert!(matches!(
        run(next, &host).await,
        Err(Error::Provider(ModelError::RateLimited { .. }))
    ));
    assert_eq!(first.requests.lock().unwrap().len(), 1);
    assert!(backup.requests.lock().unwrap().is_empty());
    assert!(host.approvals.lock().unwrap().is_empty());
    assert!(host.sleeps.lock().unwrap().is_empty());
}
