//! Exercise the runner and transports together. Count actual HTTP posts
//! and WebSocket sessions, including attempts before the first visible token.
use {
    crate::{SSE, read_request, tools},
    async_trait::async_trait,
    futures_util::StreamExt,
    moonkit_harness::{Approval, Delivery, Error, Host, RunnerEvent, Turn, run},
    moonkit_llm::{
        ChatMessage, Error as ModelError, InputTokenAccounting, LlmProvider,
        ProviderStreamTransport, ToolCall,
    },
    moonkit_providers::{AsyncOpenAiProvider, Endpoint, GenaiAdapter, GenaiProvider, Protocol},
    serde_json::{Value, json},
    std::{cell::Cell, sync::Arc, time::Duration},
    tokio::{io::AsyncWriteExt, net::TcpListener, time::timeout},
    tokio_tungstenite::accept_async,
};

struct Recorder;
#[async_trait]
impl Host for Recorder {
    fn event(&self, _: RunnerEvent) {}

    async fn sleep(&self, _: Duration) {}

    async fn approve(&self, _: &ToolCall) -> Approval {
        panic!("incomplete call dispatched")
    }
}

const DENIED: &str = "HTTP/1.1 401 Unauthorized\r\nConnection: close\r\n\r\n";
const THROTTLED: &str =
    "HTTP/1.1 429 Too Many Requests\r\nRetry-After: 0\r\nConnection: close\r\n\r\n";
const GATEWAY: &str = "HTTP/1.1 503 Unavailable\r\nConnection: close\r\n\r\n";
const SUCCESS: &str = "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nConnection: close\r\n\r\ndata: {\"choices\":[{\"delta\":{\"content\":\"ok\"}}]}\r\n\r\ndata: [DONE]\r\n\r\n";

#[derive(Debug, Clone, Copy)]
enum Model {
    Native,
    Genai,
    Async,
    Socket,
    Tool,
}

#[derive(Clone, Copy)]
enum Expect {
    Stop,
    StopWithFallback,
    ContextInterrupted,
    Retry,
    Fallback,
}

async fn trial(kind: Model, delivery: Delivery, response: &str, expect: Expect) {
    let expected = match expect {
        Expect::Stop | Expect::StopWithFallback | Expect::ContextInterrupted => 1,
        Expect::Retry | Expect::Fallback => 2,
    };
    let fallback = matches!(
        expect,
        Expect::StopWithFallback | Expect::ContextInterrupted | Expect::Fallback
    );
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}/v1", listener.local_addr().unwrap());
    let endpoint = Endpoint::new("primary", &base, Some("dummy")).unwrap();
    let model: Arc<dyn LlmProvider> = match kind {
        Model::Native | Model::Tool => Arc::new(endpoint.model("fixture")),
        Model::Genai => Arc::new(
            GenaiProvider::new(
                &endpoint,
                "fixture",
                GenaiAdapter::OpenAI,
                InputTokenAccounting::Inclusive,
            )
            .unwrap(),
        ),
        Model::Async => {
            Arc::new(AsyncOpenAiProvider::new("primary", &base, "dummy", "fixture").unwrap())
        },
        Model::Socket => Arc::new(
            endpoint
                .with_protocol(Protocol::Responses)
                .model("fixture")
                .with_stream_transport(ProviderStreamTransport::Auto),
        ),
    };
    let mut turn = Turn::new(model, vec![ChatMessage::user("hello")]);
    turn.delivery = delivery;
    if fallback {
        turn.fallbacks.push(Arc::new(
            Endpoint::new("alternate", &base, Some("other"))
                .unwrap()
                .model("backup"),
        ));
    }
    if matches!(kind, Model::Tool) {
        turn.tools
            .push(json!({"name":"double","parameters":{"type":"object","properties":{}}}));
    }
    let seen = Cell::new(0);
    let server = async {
        loop {
            let (mut sock, _) = listener.accept().await.unwrap();
            let n = seen.get();
            seen.set(n + 1);
            assert!(
                n < expected,
                "duplicate model request for {kind:?} {delivery:?}"
            );
            if matches!(kind, Model::Socket) {
                let mut ws = accept_async(sock).await.unwrap();
                let create = ws.next().await.unwrap().unwrap().into_text().unwrap();
                assert_eq!(
                    serde_json::from_str::<Value>(&create).unwrap()["type"],
                    "response.create"
                );
                ws.close(None).await.unwrap();
                continue;
            }
            let (header, body) = read_request(&mut sock).await;
            assert!(header.starts_with("post /v1/chat/completions "));
            assert_eq!(
                body["model"],
                if n != 0 && fallback {
                    "backup"
                } else {
                    "fixture"
                }
            );
            if matches!(kind, Model::Tool) {
                assert_eq!(body["tools"][0]["function"]["name"], "double");
            }
            sock.write_all(if n == 0 {
                response.as_bytes()
            } else {
                SUCCESS.as_bytes()
            })
            .await
            .unwrap();
        }
    };
    let outcome = tokio::select! {
        result = timeout(Duration::from_secs(8), run(turn, &Recorder)) => result.unwrap(),
        () = server => unreachable!(),
    };
    assert_eq!(seen.get(), expected);
    if expected == 1 {
        let Err(error) = outcome else {
            panic!("failed request succeeded")
        };
        assert!(
            if matches!(expect, Expect::ContextInterrupted) {
                matches!(
                    error,
                    Error::Interrupted(ModelError::ContextLengthInterrupted)
                )
            } else {
                matches!(error, Error::Interrupted(ModelError::DeliveryUnknown))
            },
            "{kind:?} {delivery:?} {error:?}"
        );
        assert!(!error.allows_fallback());
    } else {
        assert_eq!(outcome.unwrap().text, "ok");
    }
}

#[tokio::test]
async fn lost_headers_never_replay_or_fall_back() {
    for kind in [Model::Native, Model::Async, Model::Genai] {
        for delivery in [Delivery::Stream, Delivery::Complete] {
            for expect in [Expect::Stop, Expect::StopWithFallback] {
                for first in ["", GATEWAY] {
                    trial(kind, delivery, first, expect).await;
                }
            }
        }
    }
}

#[tokio::test]
async fn buffered_calls_cannot_trigger_another_post_or_tool() {
    let tool = json!({"choices":[{"delta":{"tool_calls":[{"index":1,"id":"id","function":{"name":"double","arguments":"{}"}}]}}]});
    for (end, expect) in [
        ("", Expect::StopWithFallback),
        (
            "data: {\"error\":{\"code\":\"context_length_exceeded\"}}\r\n\r\n",
            Expect::ContextInterrupted,
        ),
    ] {
        trial(
            Model::Tool,
            Delivery::Stream,
            &format!("{SSE}data: {tool}\r\n\r\n{end}"),
            expect,
        )
        .await;
    }
}

#[tokio::test]
async fn no_output_http_and_websocket_are_terminal() {
    trial(
        Model::Native,
        Delivery::Stream,
        SSE,
        Expect::StopWithFallback,
    )
    .await;
    trial(
        Model::Socket,
        Delivery::Stream,
        "",
        Expect::StopWithFallback,
    )
    .await;
}

#[tokio::test]
async fn real_rejections_allow_approved_fallback_and_rate_retry() {
    trial(Model::Native, Delivery::Stream, DENIED, Expect::Fallback).await;
    trial(Model::Native, Delivery::Stream, THROTTLED, Expect::Retry).await;
}

#[tokio::test]
async fn a_call_omitted_from_the_snapshot_never_reaches_approval() {
    use {futures_util::SinkExt, tokio_tungstenite::tungstenite::Message};
    for transport in [
        ProviderStreamTransport::Sse,
        ProviderStreamTransport::Websocket,
    ] {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}/v1", listener.local_addr().unwrap());
        let provider = Endpoint::new("local", &base, Some("fixture"))
            .unwrap()
            .with_protocol(Protocol::Responses)
            .model("fixture")
            .with_stream_transport(transport);
        let mut turn = Turn::new(Arc::new(provider), vec![ChatMessage::user("hello")]);
        turn.tools = tools();
        let serve = async {
            let (mut socket, _) = listener.accept().await.unwrap();
            let start = json!({"type":"response.output_item.added","output_index":0,
                "item":{"type":"function_call","status":"in_progress","call_id":"a","name":"double","arguments":"{\"value\":21}"}
            });
            let done = json!({"type":"response.completed","response":{"output":[]}});
            if transport == ProviderStreamTransport::Sse {
                read_request(&mut socket).await;
                socket
                    .write_all(format!("{SSE}data: {start}\n\ndata: {done}\n\n").as_bytes())
                    .await
                    .unwrap();
                return;
            }
            let mut ws = accept_async(socket).await.unwrap();
            ws.next().await.unwrap().unwrap();
            for event in [start, done] {
                ws.send(Message::Text(event.to_string().into()))
                    .await
                    .unwrap();
            }
        };
        let (_, outcome) = timeout(Duration::from_secs(5), async {
            tokio::join!(serve, run(turn, &Recorder))
        })
        .await
        .unwrap();
        assert!(
            matches!(outcome, Err(Error::Interrupted(ModelError::Protocol(_)))),
            "{outcome:?}"
        );
    }
}
