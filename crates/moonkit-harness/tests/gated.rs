//! Same two gates and payload as Moltis crates/providers/tests/harness_streaming.rs.
//! Polling to Pending before sending the next frame proves delivery without
//! depending on timeouts, the runtime scheduler, or the speed of the machine.
#![allow(clippy::unwrap_used, clippy::expect_used)]
use {
    async_trait::async_trait,
    futures::{channel::mpsc, poll},
    moonkit_harness::{Approval, Host, RunnerEvent, ToolOutcome, Turn, run},
    moonkit_llm::{
        ChatMessage, CompletionResponse, EventStream, LlmProvider, StreamEvent as E, ToolCall,
        Usage,
    },
    serde_json::{Value, json},
    std::{
        collections::VecDeque,
        sync::{Arc, Mutex},
        time::Duration,
    },
};

const FIRST: &str = "Checking ";
const AFTER_TOOL: &str = "The result ";
const ANSWER: &str = "is 42, obtained by doubling the input value.";

#[derive(Default)]
struct Fixture {
    with_tools: bool,
    streams: Mutex<VecDeque<mpsc::UnboundedReceiver<E>>>,
    events: Mutex<Vec<RunnerEvent>>,
    executions: Mutex<Vec<String>>,
}

impl Fixture {
    fn gate(&self) -> mpsc::UnboundedSender<E> {
        let (tx, rx) = mpsc::unbounded();
        self.streams.lock().unwrap().push_back(rx);
        tx
    }

    fn text(&self) -> String {
        self.events
            .lock()
            .unwrap()
            .iter()
            .filter_map(|e| {
                if let RunnerEvent::TextDelta(t) = e {
                    Some(t.as_str())
                } else {
                    None
                }
            })
            .collect()
    }
}

#[async_trait]
impl LlmProvider for Fixture {
    fn name(&self) -> &str {
        "custom-loopback"
    }

    fn id(&self) -> &str {
        "fixture-chat"
    }

    fn supports_tools(&self) -> bool {
        true
    }

    async fn complete(
        &self,
        _: &[ChatMessage],
        _: &[Value],
    ) -> moonkit_llm::Result<CompletionResponse> {
        unreachable!("stream required")
    }

    fn stream(&self, _: Vec<ChatMessage>) -> EventStream<'_> {
        unreachable!("tracked requests should forward even an empty schema list")
    }

    fn stream_with_tools(&self, messages: Vec<ChatMessage>, tools: Vec<Value>) -> EventStream<'_> {
        let receive = Box::pin(
            self.streams
                .lock()
                .unwrap()
                .pop_front()
                .expect("unexpected request"),
        );
        assert_eq!(self.with_tools, !tools.is_empty());
        if !tools.is_empty() {
            assert_eq!(tools[0]["name"], "double");
            assert_eq!(
                tools[0]["parameters"]["properties"]["value"]["type"],
                "integer"
            );
        }
        if messages.len() > 1 {
            assert!(
                matches!(messages.last(),Some(ChatMessage::Tool{tool_call_id,content}) if tool_call_id=="call_7" && content.contains("42"))
            );
            assert!(
                matches!(&messages[1],ChatMessage::Assistant{tool_calls,..} if tool_calls[0].metadata.as_ref().unwrap()["thought_signature"]=="opaque")
            );
        }
        receive
    }
}

#[async_trait]
impl Host for Fixture {
    fn event(&self, event: RunnerEvent) {
        self.events.lock().unwrap().push(event);
    }

    async fn sleep(&self, _: Duration) {
        unreachable!("no retries")
    }

    async fn approve(&self, call: &ToolCall) -> Approval {
        assert_eq!(call.arguments, json!({"value":21}));
        Approval::Allow
    }

    async fn execute(&self, call: &ToolCall) -> ToolOutcome {
        self.executions.lock().unwrap().push(call.id.clone());
        ToolOutcome::Success(json!({"product":2*call.arguments["value"].as_i64().unwrap()}))
    }
}

fn done() -> E {
    E::Done(Usage {
        input_tokens: 10,
        cache_read_tokens: 3,
        cache_write_tokens: 1,
        output_tokens: 7,
    })
}

fn require_send<T: Send>(future: T) -> T {
    future
}

#[tokio::test]
async fn plain_and_tool_deltas_are_visible_while_provider_withholds_the_rest() {
    for tools in [false, true] {
        let fixture = Arc::new(Fixture {
            with_tools: tools,
            ..Fixture::default()
        });
        let mut turn = Turn::new(fixture.clone(), vec![ChatMessage::user("Double 21")]);
        let first = fixture.gate();
        let next = tools.then(|| fixture.gate());
        if tools {
            turn.tools.push(
                json!({"type":"function","function":{"name":"double","parameters":{
                "type":"object","properties":{"value":{"type":"integer"}},"required":["value"]}}}),
            );
        }
        let mut task = Box::pin(require_send(run(turn, fixture.as_ref())));
        first.unbounded_send(E::Delta(FIRST.into())).unwrap();
        assert!(poll!(&mut task).is_pending());
        assert_eq!(fixture.text(), FIRST);
        let tail = if let Some(second) = next {
            let mut meta = serde_json::Map::new();
            meta.insert("thought_signature".into(), "opaque".into());
            first
                .unbounded_send(E::ToolCallStart {
                    id: "call_7".into(),
                    name: "double".into(),
                    index: 7,
                    metadata: Some(meta),
                })
                .unwrap();
            first
                .unbounded_send(E::ToolCallArgumentsDelta {
                    index: 7,
                    delta: r#"{"value":2"#.into(),
                })
                .unwrap();
            assert!(poll!(&mut task).is_pending());
            assert!(fixture.executions.lock().unwrap().is_empty());
            first
                .unbounded_send(E::ToolCallArgumentsDelta {
                    index: 7,
                    delta: "1}".into(),
                })
                .unwrap();
            first
                .unbounded_send(E::ToolCallComplete { index: 7 })
                .unwrap();
            assert!(poll!(&mut task).is_pending());
            assert!(fixture.executions.lock().unwrap().is_empty());
            first.unbounded_send(done()).unwrap();
            second.unbounded_send(E::Delta(AFTER_TOOL.into())).unwrap();
            assert!(poll!(&mut task).is_pending());
            assert_eq!(fixture.text(), format!("{FIRST}{AFTER_TOOL}"));
            assert_eq!(*fixture.executions.lock().unwrap(), ["call_7"]);
            second
        } else {
            first
        };
        for piece in ["<thi", "nk>verified</th", "ink>", ANSWER] {
            tail.unbounded_send(E::Delta(piece.into())).unwrap();
        }
        assert!(poll!(&mut task).is_pending());
        assert_eq!(
            fixture.text(),
            format!(
                "{FIRST}{}{ANSWER}",
                if tools {
                    AFTER_TOOL
                } else {
                    ""
                }
            )
        );
        tail.unbounded_send(done()).unwrap();
        let result = poll!(&mut task);
        assert!(
            result.is_ready(),
            "Done closes a call without waiting for socket EOF"
        );
        let std::task::Poll::Ready(Ok(result)) = result else {
            unreachable!()
        };
        let prefix = if tools {
            AFTER_TOOL
        } else {
            FIRST
        };
        assert_eq!(result.text, format!("{prefix}{ANSWER}"));
        let count = 1 + u32::from(tools);
        assert_eq!(result.usage.input_tokens, 10 * count);
        assert_eq!(result.usage.output_tokens, 7 * count);
        assert_eq!(result.usage.cache_read_tokens, 3 * count);
        assert_eq!(result.usage.cache_write_tokens, count);
        assert_eq!(result.request_usage.output_tokens, 7);
        let events = fixture.events.lock().unwrap();
        assert!(
            events
                .iter()
                .any(|e| matches!(e,RunnerEvent::ThinkingText(t) if t=="verified"))
        );
        assert_eq!(
            events
                .iter()
                .filter(|e| matches!(e, RunnerEvent::Finished(_)))
                .count(),
            1
        );
        assert!(matches!(events.last(), Some(RunnerEvent::Finished(Ok(())))));
    }
}
