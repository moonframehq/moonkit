#[cfg(feature = "provider-async-openai")]
use moonkit_providers::AsyncOpenAiProvider;
use {super::*, moonkit_llm::ContentPart};
#[cfg(feature = "provider-genai")]
use {
    moonkit_llm::InputTokenAccounting,
    moonkit_providers::{GenaiAdapter, GenaiProvider},
};

#[derive(Clone, Copy, Debug)]
pub(super) enum Sdk {
    #[cfg(feature = "provider-async-openai")]
    AsyncOpenAi,
    #[cfg(feature = "provider-genai")]
    Genai,
}
pub(super) const SDKS: &[Sdk] = &[
    #[cfg(feature = "provider-async-openai")]
    Sdk::AsyncOpenAi,
    #[cfg(feature = "provider-genai")]
    Sdk::Genai,
];

// Deliberately use a model whose default GenAI adapter is Anthropic.
const MODEL: &str = "claude-fixture";

impl Sdk {
    pub(super) fn provider(self, base: &str) -> Box<dyn LlmProvider> {
        match self {
            #[cfg(feature = "provider-async-openai")]
            Sdk::AsyncOpenAi => {
                Box::new(AsyncOpenAiProvider::new("alias", base, "fixture", MODEL).unwrap())
            },
            #[cfg(feature = "provider-genai")]
            Sdk::Genai => Box::new(
                GenaiProvider::new(
                    &Endpoint::new("alias", base, Some("fixture")).unwrap(),
                    MODEL,
                    GenaiAdapter::OpenAI,
                    InputTokenAccounting::Inclusive,
                )
                .unwrap(),
            ),
        }
    }
}

fn usage() -> Value {
    json!({"prompt_tokens":17,"completion_tokens":4,"total_tokens":21,"prompt_tokens_details":{"cached_tokens":3}})
}
fn part(delta: Value) -> String {
    let event = json!({"id":"c1","object":"chat.completion.chunk","created":10,"model":MODEL,"choices":[{"index":0,"delta":delta}]});
    format!("data: {event}\n\n")
}
fn check_request(header: &str, body: &Value) {
    assert!(header.starts_with("post /v1/chat/completions "));
    assert!(header.contains("authorization: bearer fixture"));
    assert!(!header.contains("openai-organization:"));
    assert!(!header.contains("openai-project:"));
    assert!(!header.contains("x-api-key:"));
    assert_eq!(body["model"], MODEL);
}
#[tokio::test]
async fn sdk_chat_accepts_a_leading_utf8_bom() {
    for sdk in SDKS {
        let first = part(json!({"content":"ok"}));
        let f = fixture(
            format!("{SSE}\u{feff}{first}data: [DONE]\n\n"),
            String::new(),
        )
        .await;
        let model = sdk.provider(&f.base);
        let events = model
            .stream(vec![ChatMessage::user("hello")])
            .collect::<Vec<_>>()
            .await;
        assert!(
            matches!(events.as_slice(), [StreamEvent::Delta(text), StreamEvent::Done(_)] if text == "ok"),
            "{sdk:?} {events:?}"
        );
        f.request.await.unwrap();
    }
}

#[tokio::test]
async fn sdk_first_delta_unlocks_reasoning_and_cache_aware_usage() {
    for sdk in SDKS {
        let first = part(json!({"content":"Checking "}));
        let end = json!({"id":"c1","object":"chat.completion.chunk","created":10,"model":MODEL,"choices":[],"usage":usage()});
        let tail = part(json!({"reasoning_content":"math"}))
            + &part(json!({"content":"42"}))
            + &format!("data: {end}\n\ndata: [DONE]\n\n");
        let f = fixture(format!("{SSE}{first}"), tail).await;
        let model = sdk.provider(&f.base);
        assert_eq!(model.name(), "alias");
        assert_eq!(model.id(), MODEL);
        let mut stream = model.stream(vec![ChatMessage::user("hello")]);
        let first = timeout(Duration::from_secs(5), stream.next())
            .await
            .unwrap();
        assert!(
            matches!(first,Some(StreamEvent::Delta(ref text)) if text=="Checking "),
            "{sdk:?} {first:?}"
        );
        f.gate.send(()).unwrap();
        let events = stream.collect::<Vec<_>>().await;
        assert!(
            matches!(events.as_slice(),[
            StreamEvent::ReasoningDelta(reason),
            StreamEvent::Delta(answer),
            StreamEvent::Done(Usage{input_tokens:14,output_tokens:4,cache_read_tokens:3,..})
        ] if reason=="math" && answer=="42"),
            "{sdk:?} {events:?}"
        );
        let (header, body) = f.request.await.unwrap();
        check_request(&header, &body);
        assert_eq!(body["stream"], true);
        assert_eq!(body["stream_options"]["include_usage"], true);
    }
}

#[tokio::test]
async fn sdk_completion_preserves_multimodal_input_and_normalizes_tokens() {
    for sdk in SDKS {
        let body = json!({"id":"c1","object":"chat.completion","created":10,"model":MODEL,"usage":usage(),
            "choices":[{"index":0,"message":{"content":"42","role":"assistant","reasoning_content":"private math"},"finish_reason":"stop"}]});
        let f = fixture(format!("{JSON}{body}"), String::new()).await;
        let model = sdk.provider(&f.base);
        let chat = ChatMessage::user_multimodal_named(
            vec![ContentPart::Text("hello".into()), ContentPart::Image {
                media_type: "image/png".into(),
                data: "Zml4dHVyZQ==".into(),
            }],
            "Alice",
        );
        let reply = model.complete(&[chat], &[]).await.unwrap();
        assert_eq!(reply.text.as_deref(), Some("42"));
        assert_eq!(
            (
                reply.usage.input_tokens,
                reply.usage.cache_read_tokens,
                reply.usage.output_tokens
            ),
            (14, 3, 4)
        );
        let (header, body) = f.request.await.unwrap();
        check_request(&header, &body);
        let msg = &body["messages"][0];
        assert_eq!(msg["content"][0]["text"], "hello");
        assert_eq!(
            msg["content"][1]["image_url"]["url"],
            "data:image/png;base64,Zml4dHVyZQ=="
        );
        #[cfg(feature = "provider-async-openai")]
        if matches!(sdk, Sdk::AsyncOpenAi) {
            assert_eq!(msg["name"], "Alice");
            assert_eq!(reply.reasoning.as_deref(), Some("private math"));
        }
    }
}

#[tokio::test]
async fn sdk_partial_stream_and_auth_failure_are_terminal_errors() {
    for sdk in SDKS {
        let first = part(json!({"content":"partial"}));
        let f = fixture(format!("{SSE}{first}"), String::new()).await;
        let model = sdk.provider(&f.base);
        let events = model
            .stream(vec![ChatMessage::user("hi")])
            .collect::<Vec<_>>()
            .await;
        assert!(
            matches!(events.as_slice(), [
                StreamEvent::Delta(_),
                StreamEvent::Error(Error::DeliveryUnknown)
            ]),
            "{sdk:?} {events:?}"
        );
        f.request.await.unwrap();
        let f = fixture(
            "HTTP/1.1 401 Unauthorized\r\nConnection: close\r\n\r\nprivate response".into(),
            String::new(),
        )
        .await;
        let model = sdk.provider(&f.base);
        let events = model
            .stream(vec![ChatMessage::user("hi")])
            .collect::<Vec<_>>()
            .await;
        assert!(
            matches!(events.as_slice(), [StreamEvent::Error(
                Error::Authentication
            )]),
            "{sdk:?} {events:?}"
        );
        f.request.await.unwrap();
    }
}

#[tokio::test]
async fn sdk_tool_requests_and_history_fail_before_the_network() {
    for sdk in SDKS {
        let f = fixture(String::new(), String::new()).await;
        let model = sdk.provider(&f.base);
        f.request.abort();
        assert!(!model.supports_tools());
        assert!(matches!(
            model.complete(&[], &tools()).await,
            Err(Error::UnsupportedTools { .. })
        ));
        assert!(matches!(
            model
                .stream(vec![ChatMessage::tool("abc", "42")])
                .next()
                .await,
            Some(StreamEvent::Error(Error::UnsupportedTools { .. }))
        ));
        assert!(matches!(
            model.stream_with_tools(vec![], tools()).next().await,
            Some(StreamEvent::Error(Error::UnsupportedTools { .. }))
        ));
    }
}

#[cfg(feature = "provider-genai")]
#[test]
fn genai_rejects_ambient_auth_and_destination_overrides() {
    let build = |key, id, adapter| {
        let endpoint = Endpoint::new("alias", "http://127.0.0.1:1/v1", key).unwrap();
        GenaiProvider::new(&endpoint, id, adapter, InputTokenAccounting::Inclusive)
    };
    assert!(matches!(
        build(None, MODEL, GenaiAdapter::OpenAI),
        Err(Error::Authentication)
    ));
    assert!(build(Some("fixture"), "../models/escape", GenaiAdapter::Gemini).is_err());
    assert!(build(Some("fixture"), "zai::model", GenaiAdapter::OpenAI).is_err());
    assert!(build(Some("fixture"), "glm", GenaiAdapter::Zai).is_err());
}
#[cfg(feature = "provider-async-openai")]
#[test]
fn async_openai_rejects_ambient_auth_and_unapproved_urls() {
    assert!(AsyncOpenAiProvider::new("alias", "http://127.0.0.1:1/v1", " ", MODEL).is_err());
    assert!(AsyncOpenAiProvider::new("alias", "http://example.test/v1", "fixture", MODEL).is_err());
}

#[tokio::test]
async fn dropping_sdk_stream_disconnects_while_waiting_for_more_tokens() {
    for sdk in SDKS {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let model = sdk.provider(&format!("http://{}/v1", listener.local_addr().unwrap()));
        let server = tokio::spawn(async move {
            let (mut socket, _) = listener.accept().await.unwrap();
            let _ = read_request(&mut socket).await;
            let first = part(json!({"content":"hello"}));
            socket
                .write_all(format!("{SSE}{first}").as_bytes())
                .await
                .unwrap();
            assert_eq!(socket.read(&mut [0; 1]).await.unwrap(), 0);
        });
        let mut events = model.stream(vec![ChatMessage::user("hi")]);
        assert!(matches!(events.next().await,Some(StreamEvent::Delta(text)) if text=="hello"));
        drop(events);
        timeout(Duration::from_secs(5), server)
            .await
            .unwrap()
            .unwrap();
    }
}

#[tokio::test]
async fn sdk_completion_does_not_retry_a_rate_limit_or_publish_provider_diagnostics() {
    for sdk in SDKS {
        let reply = json!({"error":{"type":"rate_limit_error","message":"private diagnostic"}});
        let f = fixture(format!("HTTP/1.1 429 Too Many Requests\r\nContent-Type: application/json\r\nConnection: close\r\n\r\n{reply}"),String::new()).await;
        let model = sdk.provider(&f.base);
        let error = model
            .complete(&[ChatMessage::user("test")], &[])
            .await
            .unwrap_err();
        assert!(
            matches!(error, Error::RateLimited { .. }),
            "{sdk:?} {error:?}"
        );
        assert!(!format!("{error:?}").contains("private"));
        f.request.await.unwrap();
    }
}

#[cfg(feature = "provider-genai")]
#[tokio::test]
async fn genai_anthropic_binds_the_selected_root_and_captures_native_events() {
    let first = concat!(
        "event: message_start\ndata: {\"message\":{\"usage\":{\"input_tokens\":7}}}\n\n",
        "event: content_block_start\ndata: {\"content_block\":{\"type\":\"text\"}}\n\n",
        "event: content_block_delta\ndata: {\"delta\":{\"text\":\"answer\"}}\n\n",
    );
    let tail = concat!(
        "event: content_block_stop\ndata: {}\n\n",
        "event: message_delta\ndata: {\"usage\":{\"output_tokens\":3}}\n\n",
        "event: message_stop\ndata: {}\n\n",
    );
    let f = fixture(format!("{SSE}{first}"), tail.into()).await;
    let provider = GenaiProvider::new(
        &f.endpoint,
        "gpt-fixture",
        GenaiAdapter::Anthropic,
        InputTokenAccounting::Inclusive,
    )
    .unwrap();
    let mut events = provider.stream(vec![ChatMessage::user("hello")]);
    let first = timeout(Duration::from_secs(5), events.next())
        .await
        .unwrap();
    assert!(
        matches!(first,Some(StreamEvent::Delta(ref text)) if text=="answer"),
        "{first:?}"
    );
    f.gate.send(()).unwrap();
    let tail = events.collect::<Vec<_>>().await;
    assert!(
        matches!(tail.as_slice(), [StreamEvent::Done(Usage {
            input_tokens: 7,
            output_tokens: 3,
            ..
        })]),
        "{tail:?}"
    );
    let (headers, body) = f.request.await.unwrap();
    assert!(headers.starts_with("post /v1/messages "));
    assert!(headers.contains("x-api-key: fixture"));
    assert!(!headers.contains("authorization:"));
    assert_eq!(body["model"], "gpt-fixture");
}

#[tokio::test]
async fn sdk_ambiguous_failures_never_authorize_another_attempt() {
    for sdk in SDKS {
        delivery::assert_lost_response(|f| sdk.provider(&f.base)).await;
    }
}

#[tokio::test]
async fn sdk_tool_reply_after_text_cannot_be_mistaken_for_a_local_validation_error() {
    let call = json!({"index":0,"type":"function","id":"call","function":{"name":"unexpected","arguments":"{}"}});
    let first = part(json!({"content":"starting"}));
    let end = json!({"id":"c1","object":"chat.completion.chunk","created":10,"model":MODEL,
        "choices":[{"index":0,"delta":{"tool_calls":[call]},"finish_reason":"tool_calls"}]});
    for sdk in SDKS {
        let f = fixture(
            format!("{SSE}{first}data: {end}\n\ndata: [DONE]\n\n"),
            String::new(),
        )
        .await;
        let model = sdk.provider(&f.base);
        let events = model
            .stream(vec![ChatMessage::user("hello")])
            .collect::<Vec<_>>()
            .await;
        assert!(
            matches!(events.as_slice(), [
                StreamEvent::Delta(_),
                StreamEvent::Error(Error::DeliveryUnknown)
            ]),
            "{sdk:?} {events:?}"
        );
        f.request.await.unwrap();
    }
}

#[cfg(feature = "provider-async-openai")]
#[tokio::test]
async fn async_openai_retains_extended_cache_write_counters() {
    let mut usage = usage();
    usage["prompt_tokens_details"]["cache_write_tokens"] = json!(2);
    let end = json!({"id":"c1","object":"chat.completion.chunk","created":10,"model":MODEL,"choices":[],"usage":usage});
    let text = part(json!({"content":"ok"}));
    let f = fixture(
        format!("{SSE}{text}data: {end}\n\ndata: [DONE]\n\n"),
        String::new(),
    )
    .await;
    let events = Sdk::AsyncOpenAi
        .provider(&f.base)
        .stream(vec![ChatMessage::user("hello")])
        .collect::<Vec<_>>()
        .await;
    assert!(
        matches!(
            events.last(),
            Some(StreamEvent::Done(Usage {
                input_tokens: 12,
                output_tokens: 4,
                cache_read_tokens: 3,
                cache_write_tokens: 2
            }))
        ),
        "{events:?}"
    );
    f.request.await.unwrap();
}

#[cfg(feature = "provider-genai")]
#[tokio::test]
async fn genai_anthropic_gates_crlf_and_rejects_an_interrupted_reply() {
    let first = "event: content_block_start\r\ndata: {\"content_block\":{\"type\":\"text\"}}\r\n\r\nevent: content_block_delta\r\ndata: {\"delta\":{\"text\":\"ready\"}}\r\n\r\n";
    let tail = "event: message_delta\ndata: {\"delta\":{\"stop_reason\":\"max_tokens\"}}\n\nevent: message_stop\ndata: {}\n\n";
    let f = fixture(format!("{SSE}{first}"), tail.into()).await;
    let model = GenaiProvider::new(
        &f.endpoint,
        "claude-sonnet-4-high",
        GenaiAdapter::Anthropic,
        InputTokenAccounting::Inclusive,
    )
    .unwrap();
    let mut events = model.stream(vec![ChatMessage::system("sys"), ChatMessage::user("hi")]);
    let first = timeout(Duration::from_secs(4), events.next())
        .await
        .unwrap();
    assert!(matches!(first,Some(StreamEvent::Delta(s)) if s=="ready"));
    f.gate.send(()).unwrap();
    assert!(matches!(
        events.next().await,
        Some(StreamEvent::Error(Error::Protocol(_)))
    ));
    let (header, body) = f.request.await.unwrap();
    assert!(header.contains("anthropic-beta: effort-2025-11-24"));
    assert_eq!(body["system"], "sys");
    assert_eq!(body["model"], "claude-sonnet-4");
    assert_eq!(body["max_tokens"], 64000);
    assert_eq!(body["thinking"]["budget_tokens"], 24000);
}

#[cfg(feature = "provider-genai")]
#[tokio::test]
async fn genai_chat_keeps_sdk_request_rules_and_the_finishing_delta() {
    for (adapter, model, expected) in [
        (GenaiAdapter::OpenAI, "test-low", "test"),
        (
            GenaiAdapter::Fireworks,
            "test",
            "accounts/fireworks/models/test",
        ),
        (GenaiAdapter::Xai, "test", "test"),
    ] {
        let body = json!({"choices":[{"delta":{"content":"last"},"finish_reason":"stop"}],
            "usage":{"prompt_tokens":5,"completion_tokens":7,"completion_tokens_details":{"reasoning_tokens":2},"prompt_tokens_details":{"cached_tokens":1}}});
        let f = fixture(
            format!("{SSE}data: {body}\n\ndata: [DONE]\n\n"),
            String::new(),
        )
        .await;
        let provider =
            GenaiProvider::new(&f.endpoint, model, adapter, InputTokenAccounting::Exclusive)
                .unwrap();
        let events = provider
            .stream(vec![ChatMessage::user_multimodal_named(
                vec![ContentPart::Text("check".into()), ContentPart::Image {
                    media_type: "image/png".into(),
                    data: "YQ==".into(),
                }],
                "Name",
            )])
            .collect::<Vec<_>>()
            .await;
        let output = if adapter == GenaiAdapter::Xai {
            9
        } else {
            7
        };
        assert!(
            matches!(events.as_slice(),[StreamEvent::Delta(s),StreamEvent::Done(u)]if s=="last"&&u.input_tokens==5&&u.cache_read_tokens==1&&u.output_tokens==output),
            "{events:?}"
        );
        let (headers, body) = f.request.await.unwrap();
        assert!(headers.contains("authorization: bearer fixture"));
        assert_eq!(body["model"], expected);
        assert_eq!(
            body["messages"][0]["content"][1]["image_url"]["url"],
            "data:image/png;base64,YQ=="
        );
        assert!(body["messages"][0]["name"].is_null());
        if adapter == GenaiAdapter::OpenAI {
            assert_eq!(body["reasoning_effort"], "low");
        }
        if adapter == GenaiAdapter::Fireworks {
            assert_eq!(body["max_tokens"], 256000);
        }
    }
}

#[cfg(feature = "provider-genai")]
#[tokio::test]
async fn genai_native_json_streams_reject_bom_prefixed_sse_without_panicking() {
    // Neither native protocol speaks SSE. A misconfigured endpoint can still
    // send the exact prefix that triggers RUSTSEC-2026-0733 in an SSE reader.
    for adapter in [GenaiAdapter::Cohere, GenaiAdapter::Gemini] {
        let f = fixture(format!("{SSE}\u{feff}data: [DONE]\n\n"), String::new()).await;
        let provider = GenaiProvider::new(
            &f.endpoint,
            "fixture",
            adapter,
            InputTokenAccounting::Inclusive,
        )
        .unwrap();
        let events = timeout(
            Duration::from_secs(5),
            provider
                .stream(vec![ChatMessage::user("hello")])
                .collect::<Vec<_>>(),
        )
        .await
        .unwrap();
        assert!(
            matches!(events.as_slice(), [StreamEvent::Error(
                Error::DeliveryUnknown
            )]),
            "{adapter:?} {events:?}"
        );
        timeout(Duration::from_secs(5), f.request)
            .await
            .unwrap()
            .unwrap();
    }
}

#[cfg(feature = "provider-genai")]
#[tokio::test]
async fn genai_responses_rejects_streaming_before_opening_a_socket() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}/v1", listener.local_addr().unwrap());
    let endpoint = Endpoint::new("alias", &base, Some("fixture")).unwrap();
    let provider = GenaiProvider::new(
        &endpoint,
        "fixture",
        GenaiAdapter::OpenAIResp,
        InputTokenAccounting::Inclusive,
    )
    .unwrap();
    let mut events = provider.stream(vec![ChatMessage::user("hello")]);
    tokio::select! {
        biased;
        _ = listener.accept() => panic!("unsupported stream contacted the endpoint"),
        event = events.next() => assert!(matches!(event, Some(StreamEvent::Error(Error::InvalidRequest(_)))), "{event:?}"),
    }
}

#[tokio::test]
async fn text_only_adapters_disable_harness_tool_dispatch() {
    use moonkit_harness::{Approval, Host, RunnerEvent, Turn, run};
    struct NoTools;
    #[async_trait::async_trait]
    impl Host for NoTools {
        fn event(&self, _: RunnerEvent) {}

        async fn sleep(&self, _: Duration) {
            panic!("unexpected retry")
        }

        async fn approve(&self, _: &moonkit_llm::ToolCall) -> Approval {
            panic!("unsupported tool reached approval")
        }
    }
    for sdk in SDKS {
        let text = "Here is an example.\n\x60\x60\x60tool_call\n{\"tool\":\"double\",\"arguments\":{\"value\":21}}\n\x60\x60\x60";
        let data = part(json!({"content":text}));
        let f = fixture(format!("{SSE}{data}data: [DONE]\n\n"), String::new()).await;
        let mut turn = Turn::new(sdk.provider(&f.base).into(), vec![ChatMessage::user("hi")]);
        turn.tools = tools();
        let result = run(turn, &NoTools).await.unwrap();
        assert_eq!(result.tool_calls_made, 0);
        let (_, body) = f.request.await.unwrap();
        assert_eq!(body["messages"].as_array().unwrap().len(), 1);
    }
}

#[cfg(feature = "provider-genai")]
#[tokio::test]
async fn genai_never_returns_truncated_completion_text() {
    for (adapter, body) in [
        (
            GenaiAdapter::OpenAI,
            json!({"choices":[{"message":{"role":"assistant","content":"partial"},"finish_reason":"length"}]}),
        ),
        (
            GenaiAdapter::OpenAI,
            json!({"choices":[{"message":{"role":"assistant","content":"partial"},"finish_reason":"content_filter"}]}),
        ),
        (
            GenaiAdapter::Anthropic,
            json!({"role":"assistant","model":MODEL,"content":[{"type":"text","text":"partial"}],"stop_reason":"max_tokens","usage":{"input_tokens":2,"output_tokens":1}}),
        ),
    ] {
        let f = fixture(format!("{JSON}{body}"), String::new()).await;
        let provider =
            GenaiProvider::new(&f.endpoint, MODEL, adapter, InputTokenAccounting::Inclusive)
                .unwrap();
        let result = provider.complete(&[ChatMessage::user("hi")], &[]).await;
        assert!(matches!(result, Err(Error::DeliveryUnknown)), "{result:?}");
        f.request.await.unwrap();
    }
}
