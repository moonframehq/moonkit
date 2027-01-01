use super::*;

#[tokio::test]
async fn compatible_presets_preserve_streaming_and_usage_extensions() {
    for preset in [
        "alibaba-coding",
        "cerebras",
        "custom",
        "deepinfra",
        "deepseek",
        "fireworks",
        "gemini",
        "groq",
        "kimi-code",
        "lmstudio",
        "minimax",
        "mistral",
        "moonshot",
        "nearai",
        "ollama",
        "openai",
        "openrouter",
        "venice",
        "xai",
        "zai",
        "zai-code",
    ] {
        let mut usage = json!({"prompt_tokens":7,"completion_tokens":3});
        if preset == "deepseek" {
            usage["prompt_cache_hit_tokens"] = json!(2);
        }
        let report = if preset == "groq" {
            json!({"x_groq":{"usage":usage}})
        } else {
            json!({"usage":usage})
        };
        let first = delta(json!({"content":"yes"}));
        let tail = event(report) + "data: [DONE]\r\n\r\n";
        let f = fixture(format!("{SSE}{first}"), tail).await;
        let provider = f.endpoint.with_preset(preset).model("fixture");
        let mut stream = provider.stream(vec![ChatMessage::user("hello")]);
        let text = timeout(Duration::from_secs(5), stream.next())
            .await
            .unwrap();
        assert!(
            matches!(&text, Some(StreamEvent::Delta(s)) if s == "yes"),
            "{preset} {text:?}"
        );
        f.gate.send(()).unwrap();
        let (header, body) = f.request.await.unwrap();
        assert!(header.starts_with("post /v1/chat/completions "), "{preset}");
        assert_eq!(body["stream"], true);
        let read = if preset == "deepseek" {
            2
        } else {
            0
        };
        let done = stream.next().await;
        assert!(
            matches!(&done, Some(StreamEvent::Done(u)) if u.input_tokens == 7 - read && u.output_tokens == 3 && u.cache_read_tokens == read),
            "{preset} {done:?}"
        );
        assert!(stream.next().await.is_none());
    }
}

#[tokio::test]
async fn zen_selects_wire_protocol_and_credential_header_by_model() {
    for (model, path, reply) in [
        (
            "claude-sonnet-4",
            "messages",
            json!({"content":[{"type":"text","text":"ok"}]}),
        ),
        (
            "gpt-5",
            "responses",
            json!({"output":[{"type":"reasoning","summary":[{"text":"thought"}]},{"type":"message","content":[{"type":"output_text","text":"ok"}]}]}),
        ),
        (
            "qwen3",
            "chat/completions",
            json!({"choices":[{"message":{"content":"ok"}}]}),
        ),
    ] {
        let f = fixture(format!("{JSON}{reply}"), String::new()).await;
        let answer = f
            .endpoint
            .with_preset("opencode-zen")
            .model(model)
            .complete(&[ChatMessage::user("test")], &[])
            .await
            .unwrap();
        assert_eq!(answer.text.as_deref(), Some("ok"));
        if path == "responses" {
            assert_eq!(answer.reasoning.as_deref(), Some("thought"));
        }
        let (header, body) = f.request.await.unwrap();
        assert!(header.starts_with(&format!("post /v1/{path} ")));
        assert_eq!(header.contains("x-api-key: fixture"), path == "messages");
        assert_eq!(
            header.contains("authorization: bearer fixture"),
            path != "messages"
        );
        assert_eq!(body["model"], model);
    }
}

#[tokio::test]
async fn anthropic_catalog_encodes_cursors_and_deduplicates_pages() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let root = format!("http://{}/v1", listener.local_addr().unwrap());
    let server = tokio::spawn(async move {
        for (target, page) in [
            (
                "/v1/models",
                json!({"data":[{"id":"claude-a"}],"has_more":true,"last_id":"a&b=2"}),
            ),
            (
                "/v1/models?after_id=a%26b%3d2",
                json!({"data":[{"id":"claude-a"},{"id":"claude-b"}],"has_more":false}),
            ),
        ] {
            let (mut socket, _) = listener.accept().await.unwrap();
            let header = read_request(&mut socket).await.0;
            assert!(header.starts_with(&format!("get {target} ")));
            assert!(header.contains("anthropic-version: 2023-06-01"));
            assert!(header.contains("x-api-key: fixture"));
            assert!(!header.contains("authorization:"));
            socket
                .write_all(format!("{JSON}{page}").as_bytes())
                .await
                .unwrap();
        }
    });
    let models = Endpoint::new("alias", &root, Some("fixture"))
        .unwrap()
        .with_preset("anthropic")
        .discover()
        .await
        .unwrap();
    assert_eq!(models.into_iter().map(|m| m.id).collect::<Vec<_>>(), [
        "claude-a", "claude-b"
    ]);
    server.await.unwrap();
}

#[tokio::test]
async fn catalog_routes_and_static_only_presets_are_distinct() {
    let body = json!({"models":[{"modelId":"openai/privacy-filter"},{"modelId":"test-reranker"},{"modelId":"chat","metadata":{"verifiable":true,"modelDisplayName":"Chat","architecture":{"inputModalities":["text","image"],"outputModalities":["text"]}}}]});
    let f = fixture(format!("{JSON}{body}"), String::new()).await;
    let models = f.endpoint.with_preset("nearai").discover().await.unwrap();
    assert!(
        f.request
            .await
            .unwrap()
            .0
            .starts_with("get /v1/model/list ")
    );
    assert_eq!(models.iter().map(|m| m.id.as_str()).collect::<Vec<_>>(), [
        "chat"
    ]);
    assert!(models[0].recommended);
    let caps = models[0].capabilities.unwrap();
    assert!(caps.vision && !caps.tools && !caps.reasoning);

    let body = json!({"data":[{"id":"gpt-5"}]});
    let f = fixture(format!("{JSON}{body}"), String::new()).await;
    f.endpoint
        .with_preset("openai-codex")
        .with_codex_account("test")
        .unwrap()
        .discover()
        .await
        .unwrap();
    let header = f.request.await.unwrap().0;
    assert!(header.starts_with("get /v1/models?client_version=1.0.0 "));
    assert!(header.contains("chatgpt-account-id: test"));
    assert!(header.contains("authorization: bearer fixture"));

    let endpoint = Endpoint::new("alias", "http://127.0.0.1:1/v1", Some("fixture")).unwrap();
    assert!(matches!(
        endpoint.with_preset("minimax").discover().await,
        Err(moonkit_providers::Error::NoModels)
    ));
}

#[tokio::test]
async fn account_and_device_headers_require_matching_credentials() {
    let endpoint = Endpoint::new("alias", "http://127.0.0.1:1/v1", None).unwrap();
    for endpoint in [
        endpoint.clone().with_preset("github-copilot"),
        endpoint.clone().with_copilot_enterprise(),
        endpoint.clone().with_codex_account("test").unwrap(),
        endpoint.with_kimi_device_id("test").unwrap(),
    ] {
        assert!(matches!(
            endpoint.discover().await,
            Err(moonkit_providers::Error::Request(Error::Authentication))
        ));
    }
}

#[tokio::test]
async fn mistral_returns_long_cooldowns_without_retrying_early() {
    let f = fixture(
        "HTTP/1.1 429 Too Many Requests\r\nRetry-After: 120\r\nConnection: close\r\n\r\n{}".into(),
        String::new(),
    )
    .await;
    let provider = f.endpoint.with_preset("mistral").model("fixture");
    let result = timeout(
        Duration::from_secs(5),
        provider.complete(&[ChatMessage::user("hi")], &[]),
    )
    .await
    .unwrap();
    assert!(
        matches!(result,Err(Error::RateLimited{retry_after:Some(delay)}) if delay==Duration::from_secs(120)),
        "{result:?}"
    );
    f.request.await.unwrap();
}
