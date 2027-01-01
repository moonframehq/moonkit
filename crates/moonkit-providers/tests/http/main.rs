#![cfg(feature = "http")]
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use {
    futures_util::StreamExt,
    moonkit_llm::{
        AgentToolControls, ChatMessage, Error, LlmProvider, StreamEvent, ToolChoice, Usage,
    },
    moonkit_providers::Endpoint,
    serde_json::{Value, json},
    std::time::Duration,
    tokio::{
        io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader},
        net::{TcpListener, TcpStream},
        sync::oneshot,
        task::JoinHandle,
        time::timeout,
    },
};

const SSE: &str = "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nConnection: close\r\n\r\n";
const JSON: &str = "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nConnection: close\r\n\r\n";

struct Fixture {
    #[cfg(any(feature = "provider-async-openai", feature = "provider-genai"))]
    base: String,
    endpoint: Endpoint,
    request: JoinHandle<(String, Value)>,
    gate: oneshot::Sender<()>,
}

async fn read_request(stream: &mut TcpStream) -> (String, Value) {
    let mut reader = BufReader::new(stream);
    let mut header = String::new();
    while !header.ends_with("\r\n\r\n") {
        assert_ne!(reader.read_line(&mut header).await.unwrap(), 0);
    }
    let header = header.to_ascii_lowercase();
    let len = header
        .lines()
        .find_map(|l| l.strip_prefix("content-length: "))
        .map_or(0, |l| l.parse().unwrap());
    if len == 0 {
        return (header, Value::Null);
    }
    let mut buf = vec![0; len];
    reader.read_exact(&mut buf).await.unwrap();
    (header, serde_json::from_slice(&buf).unwrap())
}

async fn fixture(first: String, tail: String) -> Fixture {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}/v1/", listener.local_addr().unwrap());
    let endpoint = Endpoint::new("alias", &base, Some("fixture")).unwrap();
    let (gate, released) = oneshot::channel();
    let request = tokio::spawn(async move {
        let (mut stream, _) = listener.accept().await.unwrap();
        let request = read_request(&mut stream).await;
        stream.write_all(first.as_bytes()).await.unwrap();
        if !tail.is_empty() {
            released.await.unwrap();
            stream.write_all(tail.as_bytes()).await.unwrap();
        }
        request
    });
    Fixture {
        #[cfg(any(feature = "provider-async-openai", feature = "provider-genai"))]
        base,
        endpoint,
        request,
        gate,
    }
}

fn event(value: Value) -> String {
    format!("data: {value}\r\n\r\n")
}
fn delta(value: Value) -> String {
    event(json!({"choices":[{"delta":value}]}))
}
fn tools() -> Vec<Value> {
    vec![
        json!({"name":"double","description":"Double an integer","parameters":{"type":"object","properties":{"value":{"type":"integer"}},"required":["value"]}}),
    ]
}

#[tokio::test]
async fn discovery_filters_non_chat_models_and_keeps_live_metadata() {
    let data = json!({"data":[{"id":"fixture-chat","context_length":32000,"name":"Fixture"},{"id":"fixture-chat"},{"id":"text-embedding-3-small"}]});
    let f = fixture(format!("{JSON}{data}"), String::new()).await;
    let models = f.endpoint.discover().await.unwrap();
    let (headers, _) = f.request.await.unwrap();
    assert!(headers.starts_with("get /v1/models "));
    assert!(headers.contains("authorization: bearer fixture"));
    assert_eq!(models.iter().map(|m| m.id.as_str()).collect::<Vec<_>>(), [
        "fixture-chat"
    ]);
    assert_eq!(models[0].display_name, "Fixture");
    assert_eq!(models[0].capabilities.unwrap().context_window, 32000);
}

#[tokio::test]
async fn first_delta_unlocks_plain_and_tool_streams() {
    for with_tools in [false, true] {
        let mut tail = delta(json!({"content":"<thi"}))
            + &delta(json!({"content":"nk>verified</th"}))
            + &delta(json!({"content":"ink>"}));
        if with_tools {
            tail += &delta(
                json!({"tool_calls":[{"index":7,"id":"call_7","extra_content":{"google":{"thought_signature":"opaque"}},"function":{"name":"double","arguments":"{\"value\":2"}}]}),
            );
            tail += &delta(
                json!({"tool_calls":[{"index":2,"id":"call_2","function":{"name":"double","arguments":"{\"value\":4}"}}]}),
            );
            tail += &delta(json!({"tool_calls":[{"index":7,"function":{"arguments":"1}"}}]}));
        } else {
            tail += &delta(json!({"content":"42 🦀"}));
        }
        tail +=
            &event(json!({"choices":[{"finish_reason":if with_tools{"tool_calls"}else{"stop"}}]}));
        tail += &event(
            json!({"choices":[],"usage":{"prompt_tokens":13,"prompt_tokens_details":{"cached_tokens":3},"completion_tokens":7}}),
        );
        tail += "data: [DONE]\r\n\r\n";
        let first = delta(json!({"content":"Checking "}));
        let f = fixture(format!("{SSE}: ping\r\n\r\n{first}"), tail).await;
        let provider = f.endpoint.model("fixture-chat");
        let messages = vec![ChatMessage::user("double 21")];
        let mut events = if with_tools {
            provider.stream_with_tools_and_options(messages, tools(), AgentToolControls {
                tool_choice: Some(ToolChoice::Tool {
                    name: "double".into(),
                }),
                ..Default::default()
            })
        } else {
            provider.stream(messages)
        };
        let first = timeout(Duration::from_secs(5), events.next())
            .await
            .expect("buffered the first event");
        assert!(
            matches!(first,Some(StreamEvent::Delta(ref s)) if s=="Checking "),
            "{first:?}"
        );
        f.gate.send(()).unwrap();
        let (header, body) = f.request.await.unwrap();
        assert!(header.starts_with("post /v1/chat/completions "));
        assert!(header.contains("authorization: bearer fixture"));
        assert_eq!(body["model"], "fixture-chat");
        assert_eq!(body["stream"], true);
        assert_eq!(body["stream_options"]["include_usage"], true);
        assert!(
            matches!(events.next().await,Some(StreamEvent::ReasoningDelta(s)) if s=="verified")
        );
        if with_tools {
            assert_eq!(
                body["tools"][0]["function"]["parameters"]["properties"]["value"]["type"],
                "integer"
            );
            assert_eq!(body["tool_choice"]["function"]["name"], "double");
            assert!(
                matches!(events.next().await,Some(StreamEvent::ToolCallStart{index:7,metadata:Some(meta),..}) if meta["thought_signature"]=="opaque")
            );
            assert!(
                matches!(events.next().await,Some(StreamEvent::ToolCallArgumentsDelta{index:7,delta}) if delta=="{\"value\":2")
            );
            assert!(matches!(
                events.next().await,
                Some(StreamEvent::ToolCallStart { index: 2, .. })
            ));
            assert!(matches!(
                events.next().await,
                Some(StreamEvent::ToolCallArgumentsDelta { index: 2, .. })
            ));
            assert!(
                matches!(events.next().await,Some(StreamEvent::ToolCallArgumentsDelta{index:7,delta}) if delta=="1}")
            );
            assert!(matches!(
                events.next().await,
                Some(StreamEvent::ToolCallComplete { index: 2 })
            ));
            assert!(matches!(
                events.next().await,
                Some(StreamEvent::ToolCallComplete { index: 7 })
            ));
        } else {
            assert!(body.get("tools").is_none());
            assert!(matches!(events.next().await,Some(StreamEvent::Delta(s)) if s=="42 🦀"));
        }
        assert!(matches!(
            events.next().await,
            Some(StreamEvent::Done(Usage {
                input_tokens: 10,
                output_tokens: 7,
                cache_read_tokens: 3,
                cache_write_tokens: 0
            }))
        ));
        assert!(events.next().await.is_none());
    }
}

#[tokio::test]
async fn interrupted_streams_never_finish_successfully_or_complete_a_partial_tool() {
    let tool = delta(
        json!({"tool_calls":[{"index":7,"id":"a","function":{"name":"double","arguments":"{\"value\":"}}]}),
    );
    for text in [
        tool.clone(),
        tool + "data: [DONE]\n\n",
        delta(json!({"content":"partial"})),
        "data: [DONE]\n\n".into(),
        "data: {bad}\n\ndata: [DONE]\n\n".into(),
        event(json!({"choices":[{"finish_reason":"length"}]})) + "data: [DONE]\n\n",
    ] {
        let f = fixture(format!("{SSE}{text}"), String::new()).await;
        let all = f
            .endpoint
            .model("test")
            .stream_with_tools(vec![], tools())
            .collect::<Vec<_>>()
            .await;
        assert!(matches!(all.last(), Some(StreamEvent::Error(_))), "{all:?}");
        assert!(!all.iter().any(|e| matches!(
            e,
            StreamEvent::Done(_) | StreamEvent::ToolCallComplete { .. }
        )));
        f.request.await.unwrap();
    }
}

#[tokio::test]
async fn preserves_retry_delay_classifies_quota_and_drops_remote_diagnostics() {
    for (status, code) in [
        (401, "bad"),
        (429, "insufficient_quota"),
        (429, "throttled"),
        (400, "context_length_exceeded"),
        (307, "bad"),
    ] {
        let body = json!({"error":{"code":code,"message":"sensitive-echo"}});
        let f=fixture(format!("HTTP/1.1 {status} Bad\r\nRetry-After: 7\r\nLocation: /v1/other\r\nConnection: close\r\n\r\n{body}"),String::new()).await;
        let all = f
            .endpoint
            .model("test")
            .stream(vec![])
            .collect::<Vec<_>>()
            .await;
        let [StreamEvent::Error(error)] = all.as_slice() else {
            panic!("{all:?}")
        };
        assert!(!format!("{error:?}").contains("sensitive-echo"));
        match code {
            "insufficient_quota" => assert!(matches!(error, Error::QuotaExceeded)),
            "throttled" => assert!(
                matches!(error,Error::RateLimited{retry_after:Some(delay)} if *delay==Duration::from_secs(7))
            ),
            "context_length_exceeded" => assert!(matches!(error, Error::ContextLengthExceeded)),
            _ if status == 307 => assert!(matches!(error, Error::Http { status: 307 })),
            _ => assert!(matches!(error, Error::Authentication)),
        }
        f.request.await.unwrap();
    }
}

#[test]
fn credentials_cannot_travel_to_unapproved_plaintext_origins_or_in_urls() {
    for url in [
        "http://example.org",
        "https://user:pass@example.org",
        "https://example.org?key=test",
        "https://example.org/#key",
        "file:///tmp",
    ] {
        assert!(Endpoint::new("test", url, None).is_err());
    }
    assert!(Endpoint::new("test", "https://example.org", Some("bad\nvalue")).is_err());
}

#[tokio::test]
async fn complete_keeps_reasoning_tool_diagnostics_and_usage() {
    let body = json!({"choices":[{"message":{"content":"<think>priv</think>answer","tool_calls":[{"id":"call_1","function":{"name":"double","arguments":"{\"value\":21}"}}]}}],"usage":{"prompt_tokens":28,"completion_tokens":10}});
    let f = fixture(format!("{JSON}{body}"), String::new()).await;
    let result = f
        .endpoint
        .model("fixture-chat")
        .complete(&[], &tools())
        .await
        .unwrap();
    assert_eq!(result.text.as_deref(), Some("answer"));
    assert_eq!(result.reasoning.as_deref(), Some("priv"));
    assert_eq!(result.tool_calls[0].arguments["value"], 21);
    assert_eq!(result.usage.input_tokens, 28);
    assert_eq!(f.request.await.unwrap().1["stream"], false);
}

mod backends;
mod continuity;
mod copilot;
mod delivery;
mod flow;
mod parity;
mod policies;
mod presets;
#[cfg(all(
    feature = "websocket",
    feature = "provider-genai",
    feature = "provider-async-openai"
))]
mod replay;
mod reuse;
#[cfg(any(feature = "provider-genai", feature = "provider-async-openai"))]
mod sdk;
mod termination;
#[cfg(feature = "websocket")]
mod websocket;

#[tokio::test]
async fn cancelling_after_output_drops_the_active_connection() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let endpoint = Endpoint::new(
        "local",
        &format!("http://{}/v1", listener.local_addr().unwrap()),
        None,
    )
    .unwrap();
    let server = tokio::spawn(async move {
        let (mut stream, _) = listener.accept().await.unwrap();
        let (headers, _) = read_request(&mut stream).await;
        assert!(!headers.contains("authorization:"));
        let first = delta(json!({"content":"started"}));
        stream
            .write_all(format!("{SSE}{first}").as_bytes())
            .await
            .unwrap();
        assert_eq!(stream.read(&mut [0; 1]).await.unwrap(), 0);
    });
    let provider = endpoint.model("test");
    let mut events = provider.stream(vec![]);
    assert!(matches!(events.next().await,Some(StreamEvent::Delta(s)) if s=="started"));
    drop(events);
    timeout(Duration::from_secs(5), server)
        .await
        .unwrap()
        .unwrap();
}

#[tokio::test]
async fn active_tools_are_filtered_and_forced_unknown_tools_fail_before_connecting() {
    let body = json!({"choices":[{"message":{"content":"pass"}}]});
    let f = fixture(format!("{JSON}{body}"), String::new()).await;
    let provider = f.endpoint.model("test");
    let mut schemas = tools();
    schemas.push(json!({"name":"private","parameters":{"type":"object"}}));
    let mut controls = AgentToolControls {
        active_tools: Some(vec!["double".into()]),
        tool_choice: Some(ToolChoice::Tool {
            name: "private".into(),
        }),
        ..Default::default()
    };
    assert!(matches!(
        provider
            .complete_with_options(&[], &schemas, &controls)
            .await,
        Err(Error::InactiveTool { .. })
    ));
    controls.tool_choice = Some(ToolChoice::Any);
    provider
        .complete_with_options(&[], &schemas, &controls)
        .await
        .unwrap();
    let (_, sent) = f.request.await.unwrap();
    assert_eq!(sent["tool_choice"], "required");
    assert_eq!(sent["tools"][0]["function"]["name"], "double");
    assert!(sent["tools"].get(1).is_none());
}
