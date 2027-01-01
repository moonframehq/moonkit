use {
    super::*,
    moonkit_llm::ProviderAttemptEvent,
    std::sync::atomic::{AtomicBool, AtomicUsize, Ordering},
};

// Count provider pulls directly. The source always has a next frame ready,
// even in tests where the consumer stops accepting output.
struct Burst {
    frames: Mutex<Option<Box<dyn Iterator<Item = E> + Send>>>,
    reads: AtomicUsize,
    dropped: AtomicBool,
}

impl Burst {
    fn new(frames: impl Iterator<Item = E> + Send + 'static) -> Arc<Self> {
        Arc::new(Self {
            frames: Mutex::new(Some(Box::new(frames))),
            reads: 0.into(),
            dropped: false.into(),
        })
    }

    fn input(self: &Arc<Self>) -> Turn {
        Turn::new(self.clone(), vec![ChatMessage::user("hello")])
    }
}

struct OnDrop<'a>(&'a AtomicBool);
impl Drop for OnDrop<'_> {
    fn drop(&mut self) {
        self.0.store(true, Ordering::Relaxed);
    }
}

#[async_trait]
impl LlmProvider for Burst {
    fn name(&self) -> &str {
        "fixture"
    }

    fn id(&self) -> &str {
        "burst"
    }

    async fn complete(
        &self,
        _: &[ChatMessage],
        _: &[Value],
    ) -> moonkit_llm::Result<CompletionResponse> {
        unreachable!()
    }

    fn stream(&self, _: Vec<ChatMessage>) -> EventStream<'_> {
        let frames = self
            .frames
            .lock()
            .unwrap()
            .take()
            .expect("unexpected replay");
        let guard = OnDrop(&self.dropped);
        Box::pin(stream::iter(frames.inspect(move |_| {
            let _ = &guard;
            self.reads.fetch_add(1, Ordering::Relaxed);
        })))
    }
}

#[derive(Default)]
struct Consumer {
    recorder: Recorder,
    wait: Mutex<Option<oneshot::Receiver<()>>>,
    accepted: AtomicUsize,
    largest: AtomicUsize,
}

#[async_trait]
impl Host for Consumer {
    async fn sleep(&self, _: Duration) {
        unreachable!()
    }

    async fn cancelled(&self) {
        self.recorder.cancelled().await
    }

    fn event(&self, event: RunnerEvent) {
        assert!(
            !matches!(
                event,
                RunnerEvent::TextDelta(_) | RunnerEvent::ThinkingText(_)
            ),
            "delta delivered twice"
        );
        self.recorder.event(event);
    }

    async fn stream_delta(&self, event: RunnerEvent) {
        let wait = self.wait.lock().unwrap().take();
        if let Some(wait) = wait {
            wait.await.unwrap();
        }
        let (RunnerEvent::TextDelta(text) | RunnerEvent::ThinkingText(text)) = &event else {
            unreachable!()
        };
        self.accepted.fetch_add(text.len(), Ordering::Relaxed);
        self.largest.fetch_max(text.len(), Ordering::Relaxed);
    }
}

fn deltas(events: &[RunnerEvent]) -> String {
    events
        .iter()
        .filter_map(|event| {
            let RunnerEvent::TextDelta(text) = event else {
                return None;
            };
            Some(text.as_str())
        })
        .collect()
}

#[tokio::test]
async fn blocked_first_delta_stops_pulls_and_cancellation_drops_the_stream() {
    for cancel in [false, true] {
        let source = Burst::new((0..4096).map(|_| E::Delta("a".into())).chain([done()]));
        let host = Consumer::default();
        let (release, wait) = oneshot::channel();
        let (stop, receiver) = oneshot::channel();
        *host.wait.lock().unwrap() = Some(wait);
        *host.recorder.cancellation.lock().unwrap() = Some(receiver);
        let mut task = Box::pin(run(source.input(), &host));
        for _ in 0..3 {
            assert!(poll!(&mut task).is_pending());
            assert_eq!(source.reads.load(Ordering::Relaxed), 1);
            assert_eq!(host.accepted.load(Ordering::Relaxed), 0);
        }
        if cancel {
            stop.send(()).unwrap();
            assert!(matches!(task.await, Err(Error::Cancelled)));
            assert_eq!(source.reads.load(Ordering::Relaxed), 1);
            assert!(release.send(()).is_err());
        } else {
            release.send(()).unwrap();
            assert_eq!(task.await.unwrap().text, "a".repeat(4096));
            assert_eq!(host.accepted.load(Ordering::Relaxed), 4096);
        }
        assert!(source.dropped.load(Ordering::Relaxed));
        let events = host.recorder.events.lock().unwrap();
        assert_eq!(
            events
                .iter()
                .filter(|e| matches!(e, RunnerEvent::Finished(_)))
                .count(),
            1
        );
        assert_eq!(
            events
                .iter()
                .any(|e| matches!(e, RunnerEvent::FinalText(_))),
            !cancel
        );
    }
}

#[tokio::test]
async fn always_ready_text_and_empty_frames_yield_before_the_burst_is_exhausted() {
    for frame in [
        E::Delta("π".into()),
        E::Delta(String::new()),
        E::ProviderRaw(json!({})),
    ] {
        let source = Burst::new(std::iter::repeat_n(frame, 4096).chain([done()]));
        let host = Recorder::default();
        let (stop, receiver) = oneshot::channel();
        *host.cancellation.lock().unwrap() = Some(receiver);
        let mut task = Box::pin(run(source.input(), &host));
        assert!(poll!(&mut task).is_pending());
        let consumed = source.reads.load(Ordering::Relaxed);
        assert!((1..=64).contains(&consumed));
        stop.send(()).unwrap();
        assert!(matches!(task.await, Err(Error::Cancelled)));
        assert_eq!(source.reads.load(Ordering::Relaxed), consumed);
        assert!(source.dropped.load(Ordering::Relaxed));
    }
}

#[tokio::test]
async fn adjacent_fragments_are_batched_without_repeating_the_final_snapshot() {
    let source = Burst::new(
        (0..16384)
            .map(|_| E::Delta("λ".into()))
            .chain([done(), E::Delta("trailing".into())]),
    );
    let host = Recorder::default();
    let result = run(source.input(), &host).await.unwrap();
    let events = host.events.lock().unwrap();
    let fragments = events
        .iter()
        .filter(|event| matches!(event, RunnerEvent::TextDelta(_)))
        .count();
    assert!(fragments <= 260, "{fragments} fragments");
    assert_eq!(result.text, "λ".repeat(16384));
    assert_eq!(deltas(&events), result.text);
    assert_eq!(source.reads.load(Ordering::Relaxed), 16385);
    assert_eq!(
        events
            .iter()
            .filter(|event| matches!(event, RunnerEvent::FinalText(_)))
            .count(),
        1
    );
}

#[tokio::test]
async fn pending_tag_prefix_is_flushed_before_tracked_failure_protocol_error_and_eof() {
    for end in [vec![E::Error(ModelError::UnexpectedEof)], vec![], vec![
        E::ToolCallComplete { index: 8 },
    ]] {
        let mut frames = vec![E::Delta("first".into()), E::Delta(" <".into())];
        frames.extend(end);
        let first = Script::new("a", [frames]);
        let mut input = turn(&first);
        input.fallbacks.push(Script::new("never", []));
        let host = Recorder::default();
        assert!(matches!(
            run(input, &host).await,
            Err(Error::Interrupted(_))
        ));
        let events = host.events.lock().unwrap();
        let failure = events
            .iter()
            .position(|event| {
                matches!(
                    event,
                    RunnerEvent::Attempt(ProviderAttemptEvent::Failed { .. })
                )
            })
            .unwrap();
        assert_eq!(deltas(&events[..failure]), "first <");
        assert_eq!(deltas(&events[failure..]), "");
        assert_eq!(
            events
                .iter()
                .filter(|event| matches!(
                    event,
                    RunnerEvent::Attempt(ProviderAttemptEvent::Failed { .. })
                ))
                .count(),
            1
        );
        assert!(
            !events
                .iter()
                .any(|event| matches!(event, RunnerEvent::FinalText(_)))
        );
        assert!(matches!(
            events.last(),
            Some(RunnerEvent::Finished(Err(Error::Interrupted(_))))
        ));
    }
}

#[tokio::test]
async fn interleaved_tools_and_reasoning_drain_before_usage_dispatch_and_completion() {
    let mut frames = vec![
        E::Delta("A".into()),
        E::Delta("B<thi".into()),
        E::Delta("nk>hidden</think>C".into()),
        E::ReasoningDelta("thought".into()),
    ];
    for index in [usize::MAX, 7] {
        frames.push(E::ToolCallStart {
            index,
            id: index.to_string(),
            name: "double".into(),
            metadata: None,
        });
        frames.push(E::ToolCallArgumentsDelta {
            index,
            delta: r#"{"value":"#.into(),
        });
    }
    for index in [7, usize::MAX] {
        frames.push(E::ToolCallArgumentsDelta {
            index,
            delta: "21}".into(),
        });
        frames.push(E::ToolCallComplete { index });
    }
    frames.push(E::Delta("D<".into()));
    frames.push(done());
    let script = Script::new("a", [frames, vec![
        E::Delta("E".into()),
        E::Delta("F".into()),
        done(),
    ]]);
    let host = Recorder::default();
    let result = run(turn(&script), &host).await.unwrap();
    assert_eq!(result.text, "EF");
    assert_eq!(*host.executions.lock().unwrap(), [
        usize::MAX.to_string(),
        "7".into()
    ]);
    let events = host.events.lock().unwrap();
    let mut sequence = String::new();
    for event in events.iter() {
        #[allow(clippy::wildcard_enum_match_arm)] // Observe only output and ordering boundaries.
        match event {
            RunnerEvent::TextDelta(text) => sequence.push_str(text),
            RunnerEvent::ThinkingText(text) => sequence.push_str(&format!("[{text}]")),
            RunnerEvent::Usage { .. } => sequence.push('|'),
            RunnerEvent::ToolCallStart { .. } => sequence.push('+'),
            RunnerEvent::FinalText(_) => sequence.push('!'),
            RunnerEvent::Finished(_) => sequence.push('.'),
            _ => {},
        }
    }
    assert_eq!(sequence, "AB[hidden]C[thought]D<|++EF|!.");
}

fn start(index: usize) -> E {
    E::ToolCallStart {
        index,
        id: format!("private-{index}"),
        name: "double".into(),
        metadata: None,
    }
}

async fn interrupted(frames: impl Iterator<Item = E> + Send + 'static) -> (Arc<Burst>, Consumer) {
    let source = Burst::new(frames.chain([done()]));
    let mut input = source.input();
    input.fallbacks.push(Script::new("never", []));
    let host = Consumer::default();
    let error = run(input, &host).await.unwrap_err();
    assert!(
        matches!(error, Error::Interrupted(ModelError::Protocol(_))),
        "{error:?}"
    );
    assert!(!error.allows_fallback());
    assert!(!format!("{error:?}").contains("private"));
    assert!(source.dropped.load(Ordering::Relaxed));
    assert!(
        !host
            .recorder
            .events
            .lock()
            .unwrap()
            .iter()
            .any(|event| matches!(
                event,
                RunnerEvent::ToolCallStart { .. }
                    | RunnerEvent::ToolCallRejected { .. }
                    | RunnerEvent::FinalText(_)
            ))
    );
    (source, host)
}

#[tokio::test]
async fn tool_count_arguments_and_metadata_are_bounded_across_completed_sparse_calls() {
    let (source, _) = interrupted((0..1100).map(|n| start(usize::MAX - n))).await;
    assert_eq!(source.reads.load(Ordering::Relaxed), 1025);

    let (source, _) = interrupted((0..12).flat_map(|index| {
        [
            start(index),
            E::ToolCallArgumentsDelta {
                index,
                delta: " ".repeat(1024 * 1024 - 2),
            },
            E::ToolCallArgumentsDelta {
                index,
                delta: "{}".into(),
            },
            E::ToolCallComplete { index },
        ]
    }))
    .await;
    assert_eq!(source.reads.load(Ordering::Relaxed), 8 * 4 + 2);

    let (source, _) = interrupted((0..12).map(|index| E::ToolCallStart {
        index,
        id: index.to_string(),
        name: "double".into(),
        metadata: Some(serde_json::Map::from_iter([(
            "private".into(),
            json!({"nested":["x".repeat(1024*1024)]}),
        )])),
    }))
    .await;
    assert_eq!(source.reads.load(Ordering::Relaxed), 8);
}

#[tokio::test]
async fn text_and_reasoning_share_a_budget_and_oversized_responses_do_not_replay() {
    let (source, host) = interrupted((0..32).map(|n| {
        let bytes = "λ".repeat(512 * 1024);
        if n % 2 == 0 {
            E::Delta(bytes)
        } else {
            E::ReasoningDelta(bytes)
        }
    }))
    .await;
    assert_eq!(source.reads.load(Ordering::Relaxed), 17);
    assert_eq!(host.accepted.load(Ordering::Relaxed), 16 * 1024 * 1024);
    assert!(host.largest.load(Ordering::Relaxed) <= 16 * 1024);
}

#[tokio::test]
async fn utf8_and_a_held_prefix_cross_batch_boundaries_without_loss() {
    let text = "🙂日".repeat(10000);
    let source = Burst::new([E::Delta("A<".into()), E::Delta(text.clone()), done()].into_iter());
    let host = Consumer::default();
    let result = run(source.input(), &host).await.unwrap();
    assert_eq!(result.text, format!("A<{text}"));
    assert_eq!(host.accepted.load(Ordering::Relaxed), result.text.len());
    assert!(host.largest.load(Ordering::Relaxed) <= 16 * 1024);
}

#[tokio::test]
async fn too_many_calls_embedded_in_text_never_start_a_partial_batch() {
    let block = "```tool_call\n{\"tool\":\"double\",\"arguments\":{\"value\":21}}\n```\n";
    let first = Script::new("a", [vec![E::Delta(block.repeat(1025)), done()]]);
    let mut input = turn(&first);
    input.tool_mode = ToolMode::Text;
    let host = Recorder::default();
    assert!(matches!(
        run(input, &host).await,
        Err(Error::Interrupted(ModelError::Protocol(_)))
    ));
    assert!(host.approvals.lock().unwrap().is_empty());
    assert!(host.executions.lock().unwrap().is_empty());
}

#[derive(Default)]
struct TailGate {
    recorder: Recorder,
    release: Mutex<Option<oneshot::Receiver<()>>>,
}

#[async_trait]
impl Host for TailGate {
    fn event(&self, event: RunnerEvent) {
        self.recorder.event(event)
    }

    async fn sleep(&self, _: Duration) {
        unreachable!()
    }

    async fn stream_delta(&self, event: RunnerEvent) {
        if matches!(&event,RunnerEvent::TextDelta(text) if text=="tail") {
            let wait = self.release.lock().unwrap().take().unwrap();
            wait.await.unwrap();
        }
        self.event(event);
    }

    async fn approve(&self, call: &ToolCall) -> Approval {
        self.recorder.approve(call).await
    }

    async fn execute(&self, call: &ToolCall) -> ToolOutcome {
        self.recorder.execute(call).await
    }
}

#[tokio::test]
async fn a_blocked_tail_holds_back_tools_usage_failure_and_completion() {
    for end in [invoke("effect"), vec![done()], vec![E::Error(
        ModelError::UnexpectedEof,
    )]] {
        let mut frames = vec![
            E::Delta("head".into()),
            E::Delta("ta".into()),
            E::Delta("il".into()),
        ];
        frames.extend(end);
        let source = Script::new("a", [frames, answer()]);
        let host = TailGate::default();
        let (send, wait) = oneshot::channel();
        *host.release.lock().unwrap() = Some(wait);
        let mut task = Box::pin(run(turn(&source), &host));
        assert!(poll!(&mut task).is_pending());
        {
            let events = host.recorder.events.lock().unwrap();
            assert_eq!(deltas(&events), "head");
            assert!(!events.iter().any(|event| matches!(
                event,
                RunnerEvent::Attempt(ProviderAttemptEvent::Failed { .. })
                    | RunnerEvent::ToolCallStart { .. }
                    | RunnerEvent::Usage { .. }
                    | RunnerEvent::ThinkingDone
                    | RunnerEvent::FinalText(_)
                    | RunnerEvent::Finished(_)
            )));
        }
        assert!(host.recorder.approvals.lock().unwrap().is_empty());
        send.send(()).unwrap();
        let result = task.await;
        let events = host.recorder.events.lock().unwrap();
        assert_eq!(deltas(&events).matches("tail").count(), 1);
        assert!(matches!(events.last(), Some(RunnerEvent::Finished(_))));
        if let Ok(answer) = result {
            assert_eq!(
                answer.text,
                if answer.tool_calls_made == 0 {
                    "headtail"
                } else {
                    "all done"
                }
            );
        } else {
            assert!(matches!(
                result,
                Err(Error::Interrupted(ModelError::UnexpectedEof))
            ));
        }
    }
}
