use {
    super::*,
    moonkit_llm::{
        AgentToolControls, ProviderAttemptEvent, TrackedEventStream, TrackedStreamEvent,
    },
    std::sync::atomic::{AtomicUsize, Ordering},
};

fn prior_tool() -> CompletionResponse {
    CompletionResponse {
        text: None,
        reasoning: None,
        tool_calls: vec![ToolCall {
            id: "effect".into(),
            name: "double".into(),
            arguments: json!({"value":21}),
            metadata: None,
            argument_diagnostic: None,
        }],
        usage: Usage::default(),
    }
}

fn failing(delivery: Delivery, with_tool: bool, error: ModelError) -> Arc<Script> {
    if delivery == Delivery::Stream {
        let mut replies = Vec::new();
        if with_tool {
            replies.push(invoke("effect"));
        }
        replies.push(vec![E::Error(error)]);
        return Script::new("primary", replies);
    }
    let script = Script::new("primary", []);
    {
        let mut queue = script.completions.lock().unwrap();
        if with_tool {
            queue.push_back(Ok(prior_tool()));
        }
        queue.push_back(Err(error));
    }
    script
}

#[tokio::test]
async fn uncertain_delivery_stops_after_exactly_one_request_even_after_a_tool() {
    for error in [
        ModelError::DeliveryUnknown,
        ModelError::ContextLengthInterrupted,
        ModelError::UnexpectedEof,
        ModelError::EmptyStream,
        ModelError::Timeout,
        ModelError::Unavailable,
        ModelError::Transport(Arc::new(std::io::Error::other("connection closed"))),
        ModelError::Protocol("missing response".into()),
        ModelError::Http { status: 408 },
        ModelError::Http { status: 500 },
        ModelError::Http { status: 503 },
        ModelError::Http { status: 504 },
    ] {
        for delivery in [Delivery::Stream, Delivery::Complete] {
            for with_tool in [true, false] {
                for allow_backup in [true, false] {
                    let primary = failing(delivery, with_tool, error.clone());
                    let backup = Script::new("backup", []);
                    let host = Recorder::default();
                    let mut input = turn(&primary);
                    input.delivery = delivery;
                    // Make compaction possible so a misclassified context
                    // interruption would issue a detectable summary request.
                    input.messages.insert(0, ChatMessage::user("older history"));
                    input.compaction.mode = CompactionMode::LlmReplace;
                    input.limits.max_server_retries = 5;
                    if allow_backup {
                        input.fallbacks.push(backup.clone());
                    }
                    let failure = run(input, &host).await.unwrap_err();
                    assert!(!failure.allows_fallback());
                    assert!(
                        matches!(&failure, Error::Interrupted(source)
                            if std::mem::discriminant(source) == std::mem::discriminant(&error)
                                && source.to_string() == error.to_string()),
                        "{failure:?}"
                    );
                    assert_eq!(
                        primary.requests.lock().unwrap().len(),
                        1 + usize::from(with_tool)
                    );
                    assert!(backup.requests.lock().unwrap().is_empty());
                    assert_eq!(
                        host.executions.lock().unwrap().len(),
                        usize::from(with_tool)
                    );
                    assert!(host.sleeps.lock().unwrap().is_empty());
                    let events = host.events.lock().unwrap();
                    assert_eq!(
                        events
                            .iter()
                            .filter(|ev| matches!(
                                ev,
                                RunnerEvent::Attempt(ProviderAttemptEvent::Started(_))
                            ))
                            .count(),
                        1 + usize::from(with_tool)
                    );
                    assert_eq!(
                        events
                            .iter()
                            .filter(|ev| matches!(
                                ev,
                                RunnerEvent::Attempt(ProviderAttemptEvent::Failed { .. })
                            ))
                            .count(),
                        1
                    );
                    assert!(matches!(
                        events.last(),
                        Some(RunnerEvent::Finished(Err(Error::Interrupted(source))))
                            if std::mem::discriminant(source) == std::mem::discriminant(&error)
                    ));
                    assert!(!events.iter().any(|ev| matches!(
                        ev,
                        RunnerEvent::RetryingAfterError { .. } | RunnerEvent::Compacted
                    )));
                }
            }
        }
    }
}

#[tokio::test]
async fn unsent_and_rate_limited_requests_retry_only_the_follow_up() {
    for delivery in [Delivery::Stream, Delivery::Complete] {
        for error in [
            ModelError::NotSent,
            ModelError::RateLimited { retry_after: None },
            ModelError::Http { status: 429 },
        ] {
            let primary = failing(delivery, true, error);
            primary.replies.lock().unwrap().push_back(answer());
            primary.complete_next("all done");
            let mut input = turn(&primary);
            input.delivery = delivery;
            let host = Recorder::default();
            run(input, &host).await.unwrap();
            assert_eq!(*host.executions.lock().unwrap(), ["effect"]);
            assert_eq!(host.sleeps.lock().unwrap().len(), 1);
            let requests = primary.requests.lock().unwrap();
            assert_eq!(requests.len(), 3);
            assert_eq!(requests[1], requests[2]);
            assert!(
                matches!(requests[2].0.last(),Some(ChatMessage::Tool{tool_call_id,..}) if tool_call_id=="effect")
            );
        }
    }
}

#[tokio::test]
async fn unsent_has_a_finite_budget_and_rejections_can_route_to_approved_backups() {
    for delivery in [Delivery::Stream, Delivery::Complete] {
        let script = failing(delivery, false, ModelError::NotSent);
        script
            .replies
            .lock()
            .unwrap()
            .push_back(vec![E::Error(ModelError::NotSent)]);
        script
            .completions
            .lock()
            .unwrap()
            .push_back(Err(ModelError::NotSent));
        let mut input = turn(&script);
        input.delivery = delivery;
        let host = Recorder::default();
        let error = run(input, &host).await.unwrap_err();
        assert!(error.allows_fallback());
        assert!(matches!(error, Error::Provider(ModelError::NotSent)));
        assert_eq!(script.requests.lock().unwrap().len(), 2);
        assert_eq!(host.sleeps.lock().unwrap().len(), 1);

        for error in [
            ModelError::NotSent,
            ModelError::Authentication,
            ModelError::QuotaExceeded,
            ModelError::PermissionDenied,
            ModelError::ModelNotFound,
            ModelError::Http { status: 429 },
        ] {
            let script = failing(delivery, false, error);
            let backup = Script::new("approved", [answer()]);
            backup.complete_next("all done");
            let mut input = turn(&script);
            input.delivery = delivery;
            input.fallbacks.push(backup.clone());
            let host = Recorder::default();
            let result = run(input, &host).await.unwrap();
            assert_eq!(result.provider.provider, "approved");
            assert_eq!(script.requests.lock().unwrap().len(), 1);
            assert_eq!(backup.requests.lock().unwrap().len(), 1);
            assert!(host.sleeps.lock().unwrap().is_empty());
        }
    }
}

#[tokio::test]
async fn even_invisible_progress_prevents_compaction_retry_or_rerouting() {
    let buffered = call(0, "uncommitted", "double", r#"{"value":21}"#);
    for prefix in [
        buffered,
        vec![E::ProviderRaw(json!({"response":"accepted"}))],
        vec![E::Delta(String::new())],
        vec![E::ReasoningDelta(String::new())],
    ] {
        for failure in [
            ModelError::NotSent,
            ModelError::ContextLengthExceeded,
            ModelError::RateLimited { retry_after: None },
        ] {
            let mut events = prefix.clone();
            events.push(E::Error(failure));
            let primary = Script::new("main", [events]);
            let mut input = turn(&primary);
            input.messages.insert(0, ChatMessage::user("history"));
            input.fallbacks.push(Script::new("backup", []));
            let host = Recorder::default();
            let error = run(input, &host).await.unwrap_err();
            assert!(!error.allows_fallback());
            assert!(matches!(error, Error::Interrupted(_)));
            assert!(host.approvals.lock().unwrap().is_empty());
            assert_eq!(primary.requests.lock().unwrap().len(), 1);
            assert!(
                !host
                    .events
                    .lock()
                    .unwrap()
                    .iter()
                    .any(|e| matches!(e, RunnerEvent::Compacted))
            );
        }
    }
}

// A wrapper reports a lost response and would poll another request next.
// Neither the terminal error nor dropping the stream depends on a wall clock.
#[derive(Default)]
struct Wrapper {
    starts: AtomicUsize,
}
impl Wrapper {
    fn events(&self) -> [ProviderAttemptEvent; 2] {
        self.starts.fetch_add(1, Ordering::Relaxed);
        let identity = ProviderIdentity::new(self.name(), self.id());
        [
            ProviderAttemptEvent::Started(identity.clone()),
            ProviderAttemptEvent::Failed {
                identity,
                error: ModelError::DeliveryUnknown,
            },
        ]
    }
}

#[async_trait]
impl LlmProvider for Wrapper {
    fn name(&self) -> &str {
        "wrapper"
    }

    fn id(&self) -> &str {
        "model"
    }

    async fn complete(
        &self,
        _: &[ChatMessage],
        _: &[Value],
    ) -> moonkit_llm::Result<CompletionResponse> {
        unreachable!()
    }

    fn stream(&self, _: Vec<ChatMessage>) -> EventStream<'_> {
        unreachable!()
    }

    fn stream_with_tools_and_options_tracked(
        &self,
        _: Vec<ChatMessage>,
        _: Vec<Value>,
        _: AgentToolControls,
    ) -> TrackedEventStream<'_> {
        use futures::StreamExt;
        let next = stream::once(async {
            self.starts.fetch_add(1, Ordering::Relaxed);
            TrackedStreamEvent::Event(E::Error(ModelError::NotSent))
        });
        Box::pin(stream::iter(self.events().map(TrackedStreamEvent::Attempt)).chain(next))
    }

    async fn complete_with_options_tracked(
        &self,
        _: &[ChatMessage],
        _: &[Value],
        _: &AgentToolControls,
        track: &mut (dyn FnMut(ProviderAttemptEvent) + Send),
    ) -> moonkit_llm::Result<CompletionResponse> {
        for event in self.events() {
            track(event);
        }
        tokio::task::yield_now().await;
        self.starts.fetch_add(1, Ordering::Relaxed);
        Err(ModelError::NotSent)
    }
}

#[tokio::test]
async fn tracked_ambiguous_failure_ends_polling_before_provider_side_fallback() {
    for delivery in [Delivery::Stream, Delivery::Complete] {
        let provider = Arc::new(Wrapper::default());
        let mut input = Turn::new(provider.clone(), vec![ChatMessage::user("test")]);
        input.delivery = delivery;
        let error = run(input, &Recorder::default()).await.unwrap_err();
        assert!(matches!(
            error,
            Error::Interrupted(ModelError::DeliveryUnknown)
        ));
        assert_eq!(provider.starts.load(Ordering::Relaxed), 1);
    }
}

#[tokio::test]
async fn explicit_overflow_after_a_tool_recovers_only_the_rejected_request() {
    for delivery in [Delivery::Stream, Delivery::Complete] {
        let primary = failing(delivery, true, ModelError::ContextLengthExceeded);
        primary.complete_next("summarized");
        primary.complete_next("all done");
        primary.replies.lock().unwrap().push_back(answer());
        let mut input = turn(&primary);
        input
            .messages
            .insert(0, ChatMessage::user("prior conversation"));
        input.delivery = delivery;
        input.compaction.mode = CompactionMode::LlmReplace;
        let host = Recorder::default();
        assert_eq!(run(input, &host).await.unwrap().text, "all done");
        assert_eq!(*host.executions.lock().unwrap(), ["effect"]);
        let requests = primary.requests.lock().unwrap();
        assert_eq!(requests.len(), 4);
        assert!(requests[2].1.is_empty());
        for index in [1, 3] {
            assert!(
                matches!(requests[index].0.last(),Some(ChatMessage::Tool{tool_call_id,..}) if tool_call_id=="effect")
            );
        }
        assert_eq!(
            host.events
                .lock()
                .unwrap()
                .iter()
                .filter(|ev| matches!(ev, RunnerEvent::Compacted))
                .count(),
            1
        );
    }
}

#[tokio::test]
async fn retry_after_compaction_reuses_the_confirmed_summary_and_tool_effect() {
    let script = Script::new("main", [
        invoke("effect"),
        vec![E::Error(ModelError::ContextLengthExceeded)],
        vec![E::Error(ModelError::NotSent)],
        answer(),
    ]);
    script.complete_next("confirmed handoff");
    let mut input = turn(&script);
    input.messages.insert(0, ChatMessage::user("older history"));
    input.compaction.mode = CompactionMode::LlmReplace;
    let host = Recorder::default();
    run(input, &host).await.unwrap();
    assert_eq!(*host.executions.lock().unwrap(), ["effect"]);
    let requests = script.requests.lock().unwrap();
    assert_eq!(requests.len(), 5);
    assert_eq!(requests[3], requests[4]);
    assert_eq!(
        requests
            .iter()
            .filter(|(_, tools)| tools.is_empty())
            .count(),
        1
    );
    assert!(format!("{:?}", requests[4].0).contains("confirmed handoff"));
}

#[test]
fn outer_routing_requires_a_safe_error_and_no_interruption() {
    for rejection in [
        ModelError::Authentication,
        ModelError::PermissionDenied,
        ModelError::QuotaExceeded,
        ModelError::NotSent,
        ModelError::RateLimited { retry_after: None },
        ModelError::ModelNotFound,
        ModelError::Http { status: 429 },
    ] {
        assert!(Error::Provider(rejection.clone()).allows_fallback());
        assert!(!Error::Interrupted(rejection).allows_fallback());
    }
    for ambiguous in [
        ModelError::Timeout,
        ModelError::DeliveryUnknown,
        ModelError::Unavailable,
        ModelError::UnexpectedEof,
        ModelError::EmptyStream,
        ModelError::ContextLengthExceeded,
        ModelError::ContextLengthInterrupted,
        ModelError::Http { status: 503 },
    ] {
        assert!(!Error::Provider(ambiguous.clone()).allows_fallback());
        assert!(!Error::Interrupted(ambiguous).allows_fallback());
    }
}

#[tokio::test]
async fn accepted_context_exhaustion_preserves_the_partial_answer_and_exact_diagnosis() {
    let primary = Script::new("primary", [vec![
        E::Delta("first paragraph".into()),
        E::Error(ModelError::ContextLengthInterrupted),
    ]]);
    let backup = Script::new("backup", []);
    let mut input = turn(&primary);
    input.messages.insert(0, ChatMessage::user("older history"));
    input.compaction.mode = CompactionMode::LlmReplace;
    input.fallbacks.push(backup.clone());
    let host = Recorder::default();
    let error = run(input, &host).await.unwrap_err();
    assert!(matches!(
        error,
        Error::Interrupted(ModelError::ContextLengthInterrupted)
    ));
    assert!(!error.allows_fallback());
    assert_eq!(primary.requests.lock().unwrap().len(), 1);
    assert!(backup.requests.lock().unwrap().is_empty());
    let events = host.events.lock().unwrap();
    assert!(
        events
            .iter()
            .any(|event| matches!(event,RunnerEvent::TextDelta(text) if text=="first paragraph"))
    );
    assert!(!events.iter().any(|event| matches!(
        event,
        RunnerEvent::Compacted | RunnerEvent::RetryingAfterError { .. } | RunnerEvent::FinalText(_)
    )));
    assert!(matches!(
        events.last(),
        Some(RunnerEvent::Finished(Err(Error::Interrupted(
            ModelError::ContextLengthInterrupted
        ))))
    ));
}
