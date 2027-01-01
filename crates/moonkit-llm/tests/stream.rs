use std::sync::atomic::{AtomicBool, Ordering};

use {
    async_trait::async_trait,
    futures_util::{FutureExt, StreamExt, stream},
    moonkit_llm::*,
    serde_json::{Value, json},
};

#[derive(Default)]
struct Provider {
    released: AtomicBool,
    dropped: AtomicBool,
}

struct InFlight<'a>(&'a AtomicBool);

impl Drop for InFlight<'_> {
    fn drop(&mut self) {
        self.0.store(true, Ordering::SeqCst);
    }
}

#[async_trait]
impl LlmProvider for Provider {
    fn name(&self) -> &str {
        "local"
    }

    fn id(&self) -> &str {
        "stub-model"
    }

    fn context_window(&self) -> u32 {
        42_000
    }

    async fn complete(&self, _: &[ChatMessage], tools: &[Value]) -> Result<CompletionResponse> {
        if tools.is_empty() {
            return Err(Error::Authentication);
        }
        Ok(CompletionResponse {
            text: Some(json!(tools).to_string()),
            ..Default::default()
        })
    }

    fn stream(&self, messages: Vec<ChatMessage>) -> EventStream<'_> {
        if messages.is_empty() {
            return stream::empty().boxed();
        }
        Box::pin(async_stream::stream! {
            let _request = InFlight(&self.dropped);
            yield StreamEvent::ReasoningDelta("thinking".into());
            yield StreamEvent::Delta("first".into());
            assert!(self.released.load(Ordering::SeqCst), "read ahead of the caller");
            yield StreamEvent::Done(Usage { output_tokens: 1, ..Default::default() });
        })
    }
}

fn next(stream: &mut TrackedEventStream<'_>) -> Option<TrackedStreamEvent> {
    let poll = stream.next().now_or_never();
    assert!(poll.is_some(), "fixture should not need an executor");
    poll.flatten()
}

#[test]
fn default_model_metadata_returns_context_window() {
    let provider: &dyn LlmProvider = &Provider::default();
    let meta = provider.model_metadata().now_or_never().unwrap().unwrap();
    assert_eq!(meta.id, "stub-model");
    assert_eq!(meta.context_length, 42_000);
}

#[test]
fn tracked_stream_returns_each_fragment_before_requesting_the_next() {
    let fixture = Provider::default();
    let provider: &dyn LlmProvider = &fixture;
    let mut events = provider.stream_with_tools_and_options_tracked(
        vec![ChatMessage::user("hi")],
        vec![],
        AgentToolControls::default(),
    );
    assert!(
        matches!(next(&mut events), Some(TrackedStreamEvent::Attempt(ProviderAttemptEvent::Started(identity))) if identity == ProviderIdentity::new("local", "stub-model"))
    );
    assert!(
        matches!(next(&mut events), Some(TrackedStreamEvent::Event(StreamEvent::ReasoningDelta(text))) if text == "thinking")
    );
    assert!(
        matches!(next(&mut events), Some(TrackedStreamEvent::Event(StreamEvent::Delta(text))) if text == "first")
    );
    fixture.released.store(true, Ordering::SeqCst);
    assert!(
        matches!(next(&mut events), Some(TrackedStreamEvent::Event(StreamEvent::Done(usage))) if usage.output_tokens == 1)
    );
    assert!(next(&mut events).is_none());
    assert!(fixture.dropped.load(Ordering::SeqCst));
}

#[test]
fn probe_drops_request_after_first_text() {
    let fixture = Provider::default();
    fixture.probe().now_or_never().unwrap().unwrap();
    assert!(fixture.dropped.load(Ordering::SeqCst));
}

#[test]
fn dropping_a_tracked_stream_cancels_in_flight_work() {
    let fixture = Provider::default();
    let mut events = fixture.stream_with_tools_and_options_tracked(
        vec![ChatMessage::user("hi")],
        vec![],
        AgentToolControls::default(),
    );
    next(&mut events);
    next(&mut events);
    assert!(!fixture.dropped.load(Ordering::SeqCst));
    drop(events);
    assert!(fixture.dropped.load(Ordering::SeqCst));
}

#[test]
fn eof_reports_failed_attempt_and_one_terminal_error() {
    let fixture = Provider::default();
    let mut events =
        fixture.stream_with_tools_and_options_tracked(vec![], vec![], Default::default());
    assert!(matches!(
        next(&mut events),
        Some(TrackedStreamEvent::Attempt(ProviderAttemptEvent::Started(
            _
        )))
    ));
    assert!(
        matches!(next(&mut events),Some(TrackedStreamEvent::Attempt(ProviderAttemptEvent::Failed {identity, error: Error::UnexpectedEof})) if identity == ProviderIdentity::new("local","stub-model"))
    );
    assert!(matches!(
        next(&mut events),
        Some(TrackedStreamEvent::Event(StreamEvent::Error(
            Error::UnexpectedEof
        )))
    ));
    assert!(next(&mut events).is_none());
}

#[test]
fn tracked_completion_preserves_failure_type_and_identity() {
    let fixture = Provider::default();
    let mut attempts = Vec::new();
    let result = fixture
        .complete_with_options_tracked(&[], &[], &Default::default(), &mut |a| attempts.push(a))
        .now_or_never()
        .unwrap();
    assert!(matches!(result, Err(Error::Authentication)));
    assert!(
        matches!(&attempts[..], [ProviderAttemptEvent::Started(a), ProviderAttemptEvent::Failed {identity: b, error: Error::Authentication}] if a==b)
    );
}

#[test]
fn defaults_reject_unimplemented_tool_calls_and_forced_choice() {
    let provider = Provider::default();
    let mut events = provider.stream_with_tools(vec![], vec![json!({"function":{"name":"read"}})]);
    assert!(matches!(
        events.next().now_or_never(),
        Some(Some(StreamEvent::Error(Error::UnsupportedTools { .. })))
    ));
    assert!(events.next().now_or_never().unwrap().is_none());
    let options = AgentToolControls {
        tool_choice: Some(ToolChoice::Any),
        ..Default::default()
    };
    let mut events = provider.stream_with_tools_and_options(vec![], vec![], options);
    assert!(matches!(
        events.next().now_or_never(),
        Some(Some(StreamEvent::Error(
            Error::UnsupportedToolChoice { .. }
        )))
    ));
}

#[test]
fn default_completion_honors_active_subset_and_off_switch() {
    let provider = Provider::default();
    let tools = [
        json!({"function":{"name":"read"}}),
        json!({"name":"edit"}),
        json!({}),
    ];
    let mut options = AgentToolControls {
        active_tools: Some(vec!["read".into()]),
        ..Default::default()
    };
    let reply = provider
        .complete_with_options(&[], &tools, &options)
        .now_or_never()
        .unwrap()
        .unwrap();
    assert_eq!(reply.text.unwrap(), json!([tools[0]]).to_string());
    options.tool_choice = Some(ToolChoice::None);
    assert!(matches!(
        provider
            .complete_with_options(&[], &tools, &options)
            .now_or_never(),
        Some(Err(Error::Authentication))
    ));
}
