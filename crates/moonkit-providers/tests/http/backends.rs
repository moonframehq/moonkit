use {
    super::*,
    moonkit_llm::ReasoningEffort,
    moonkit_providers::{Protocol, catalogs::fallback_models},
};

#[tokio::test]
async fn anthropic_cache_usage_thinking_and_sparse_tools_stay_separate() {
    let first = event(
        json!({"type":"message_start","message":{"usage":{"input_tokens":8,"cache_read_input_tokens":4,"cache_creation_input_tokens":1}}}),
    ) + &event(
        json!({"type":"content_block_delta","index":0,"delta":{"type":"thinking_delta","thinking":"plan"}}),
    );
    let tail = event(
        json!({"type":"content_block_delta","index":1,"delta":{"type":"text_delta","text":"answer"}}),
    ) + &event(
        json!({"type":"content_block_start","index":8,"content_block":{"type":"tool_use","id":"tc","name":"double"}}),
    ) + &event(
        json!({"type":"content_block_delta","index":8,"delta":{"type":"input_json_delta","partial_json":"{\"value\":21}"}}),
    ) + &event(json!({"type":"content_block_stop","index":8}))
        + &event(json!({"type":"message_delta","usage":{"output_tokens":6}}))
        + &event(json!({"type":"message_stop"}));
    let f = fixture(format!("{SSE}{first}"), tail).await;
    let model = f
        .endpoint
        .with_preset("anthropic")
        .model("claude-sonnet-4")
        .with_effort(ReasoningEffort::Low);
    let mut events = model.stream_with_tools(
        vec![ChatMessage::system("system"), ChatMessage::user("hello")],
        tools(),
    );
    assert!(
        matches!(timeout(Duration::from_secs(5),events.next()).await.unwrap(),Some(StreamEvent::ReasoningDelta(s)) if s=="plan")
    );
    f.gate.send(()).unwrap();
    let (headers, body) = f.request.await.unwrap();
    assert!(headers.starts_with("post /v1/messages "));
    assert!(headers.contains("x-api-key: fixture"));
    assert!(headers.contains("anthropic-version: 2023-06-01"));
    assert!(!headers.contains("authorization:"));
    assert_eq!(body["thinking"]["budget_tokens"], 4096);
    assert_eq!(body["system"][0]["cache_control"]["type"], "ephemeral");
    assert_eq!(body["tools"][0]["name"], "double");
    let tail = events.collect::<Vec<_>>().await;
    assert!(
        matches!(tail.as_slice(), [
            StreamEvent::Delta(_),
            StreamEvent::ToolCallStart { index: 8, .. },
            StreamEvent::ToolCallArgumentsDelta { index: 8, .. },
            StreamEvent::ToolCallComplete { index: 8 },
            StreamEvent::Done(Usage {
                input_tokens: 8,
                cache_read_tokens: 4,
                cache_write_tokens: 1,
                output_tokens: 6
            })
        ]),
        "{tail:?}"
    );
}

#[tokio::test]
async fn codex_collects_stream_only_completion_and_final_arguments_without_deltas() {
    let body = event(json!({"type":"response.reasoning_summary_text.delta","delta":"plan"}))
        + &event(
            json!({"type":"response.output_item.added","output_index":7,"item":{"type":"function_call","name":"double","call_id":"call"}}),
        )
        + &event(
            json!({"type":"response.function_call_arguments.done","output_index":7,"arguments":"{\"value\":21}"}),
        )
        + &event(
            json!({"type":"response.completed","response":{"usage":{"input_tokens":15,"input_tokens_details":{"cached_tokens":7}}}}),
        );
    let f = fixture(format!("{SSE}{body}"), String::new()).await;
    let model = f
        .endpoint
        .with_preset("openai-codex")
        .with_codex_account("fixture-account")
        .unwrap()
        .model("gpt-6.2-sol")
        .with_effort(ReasoningEffort::ExtraHigh);
    let result = model
        .complete(
            &[ChatMessage::system("system"), ChatMessage::user("hello")],
            &tools(),
        )
        .await
        .unwrap();
    assert_eq!(result.tool_calls[0].arguments["value"], 21);
    assert_eq!(result.reasoning.as_deref(), Some("plan"));
    assert_eq!(result.usage.input_tokens, 8);
    let (headers, body) = f.request.await.unwrap();
    assert!(headers.starts_with("post /v1/responses "));
    assert!(headers.contains("chatgpt-account-id: fixture-account"));
    assert_eq!(body["stream"], true);
    assert_eq!(body["store"], false);
    assert_eq!(body["input"][0]["role"], "developer");
    assert_eq!(body["reasoning"]["effort"], "xhigh");
}

#[tokio::test]
async fn responses_interruption_cannot_be_mistaken_for_completion() {
    let body = event(json!({"type":"response.output_text.delta","delta":"partial"}))
        + &event(json!({"type":"response.incomplete"}))
        + "data: [DONE]\n\n";
    let f = fixture(format!("{SSE}{body}"), String::new()).await;
    let events = f
        .endpoint
        .with_protocol(Protocol::Responses)
        .model("test")
        .stream(vec![])
        .collect::<Vec<_>>()
        .await;
    assert!(matches!(events.as_slice(), [
        StreamEvent::Delta(_),
        StreamEvent::Error(Error::Protocol(_))
    ]));
    f.request.await.unwrap();
}

#[tokio::test]
async fn copilot_merges_live_metadata_with_the_responses_requirement() {
    let body =
        json!({"data":[{"id":"gpt-5.6-sol","capabilities":{"limits":{"maxInputTokens":400000}}}]});
    let f = fixture(format!("{JSON}{body}"), String::new()).await;
    let models = f
        .endpoint
        .with_preset("github-copilot")
        .discover()
        .await
        .unwrap();
    let (headers, _) = f.request.await.unwrap();
    assert!(headers.contains("editor-version: vscode/"));
    let caps = models[0].capabilities.unwrap();
    assert!(caps.requires_responses_api);
    assert_eq!(caps.context_window, 400000);
}

#[tokio::test]
async fn ollama_uses_native_catalog_and_metadata_endpoints() {
    let tags = json!({"models":[{"name":"qwen3:latest"},{"name":"qwen3:latest"}]});
    let f = fixture(format!("{JSON}{tags}"), String::new()).await;
    let models = f.endpoint.with_preset("ollama").discover().await.unwrap();
    assert_eq!(models[0].id, "qwen3:latest");
    assert!(f.request.await.unwrap().0.starts_with("get /api/tags "));
    let show =
        json!({"capabilities":["completion","tools"],"model_info":{"qwen3.context_length":32000}});
    let f = fixture(format!("{JSON}{show}"), String::new()).await;
    let caps = f
        .endpoint
        .with_preset("ollama")
        .model("qwen3:latest")
        .discover_capabilities()
        .await
        .unwrap();
    assert!(caps.tools);
    assert!(!caps.vision);
    assert_eq!(caps.context_window, 32000);
    assert!(f.request.await.unwrap().0.starts_with("post /api/show "));
}

#[test]
fn static_fallbacks_have_unique_ids_and_are_separate_from_custom_endpoints() {
    for preset in [
        "anthropic",
        "gemini",
        "mistral",
        "fireworks",
        "alibaba-coding",
        "github-copilot",
        "openai",
        "openai-codex",
        "opencode-zen",
        "kimi-code",
        "deepinfra",
        "deepseek",
        "moonshot",
        "zai",
        "minimax",
        "cerebras",
    ] {
        let models = fallback_models(preset);
        let mut ids = std::collections::HashSet::new();
        assert!(!models.is_empty(), "{preset}");
        assert!(
            models.iter().all(|model| ids.insert(model.id.as_str())),
            "{preset}"
        );
    }
    assert!(fallback_models("custom").is_empty());
}

#[tokio::test]
async fn codex_image_requires_success_and_handles_both_wire_locations_once() {
    use moonkit_providers::ImageGenerationRequest;
    let item = json!({"type":"image_generation_call","result":"Zml4dHVyZQ=="});
    let ready = event(json!({"type":"response.output_item.done","item":item}));
    let completed = event(json!({"type":"response.completed","response":{"output":[item]}}));
    for prefix in ["", &ready] {
        let f = fixture(format!("{SSE}{prefix}{completed}"), String::new()).await;
        let endpoint = f.endpoint.with_codex_account("fixture-account").unwrap();
        let mut request = ImageGenerationRequest::new(" fixture ");
        request.output_format = "webp".into();
        let result = endpoint.generate_image(request).await.unwrap();
        let (headers, body) = f.request.await.unwrap();
        assert!(headers.starts_with("post /v1/responses "));
        assert!(headers.contains("chatgpt-account-id: fixture-account"));
        assert_eq!(body["tools"][0]["output_format"], "webp");
        assert_eq!(body["input"][0]["content"][0]["text"], "fixture");
        assert_eq!(body["store"], false);
        assert_eq!(
            result
                .images
                .iter()
                .map(|i| i.data_uri())
                .collect::<Vec<_>>(),
            ["data:image/webp;base64,Zml4dHVyZQ=="]
        );
    }
    let failed =
        event(json!({"type":"response.failed","response":{"error":{"code":"insufficient_quota"}}}));
    let f = fixture(format!("{SSE}{ready}{failed}"), String::new()).await;
    let endpoint = f.endpoint.with_codex_account("fixture-account").unwrap();
    assert!(matches!(
        endpoint
            .generate_image(ImageGenerationRequest::new("fixture"))
            .await,
        Err(Error::DeliveryUnknown)
    ));
    let malformed = event(
        json!({"type":"response.completed","response":{"output":[{"type":"image_generation_call","result":"!malformed!"}]}}),
    );
    let f = fixture(format!("{SSE}{malformed}"), String::new()).await;
    let endpoint = f.endpoint.with_codex_account("fixture-account").unwrap();
    assert!(matches!(
        endpoint
            .generate_image(ImageGenerationRequest::new("fixture"))
            .await,
        Err(Error::Protocol(_))
    ));
}

#[tokio::test]
async fn terminal_image_output_is_authoritative_and_must_be_successful() {
    use moonkit_providers::ImageGenerationRequest;
    let item = json!({"type":"image_generation_call","result":"YQ=="});
    let ready = event(json!({"type":"response.output_item.done","item":item}));
    for snapshot in [
        json!({"status":"failed"}),
        json!({"error":{"code":"invalid"}}),
        json!({"incomplete_details":{"reason":"max_output_tokens"}}),
        json!({"output":[]}),
        json!({"output":[{"type":"image_generation_call","status":"failed","result":"YQ=="}]}),
    ] {
        let done = event(json!({"type":"response.completed","response":snapshot}));
        let f = fixture(format!("{SSE}{ready}{done}"), String::new()).await;
        let endpoint = f.endpoint.with_codex_account("account").unwrap();
        assert!(
            endpoint
                .generate_image(ImageGenerationRequest::new("fixture"))
                .await
                .is_err(),
            "{snapshot}"
        );
        f.request.await.unwrap();
    }
    let done = event(
        json!({"type":"response.completed","response":{"output":[item,{"type":"image_generation_call","result":"Yg=="}]}}),
    );
    let f = fixture(format!("{SSE}{ready}{done}"), String::new()).await;
    let endpoint = f.endpoint.with_codex_account("account").unwrap();
    let result = endpoint
        .generate_image(ImageGenerationRequest::new("fixture"))
        .await
        .unwrap();
    assert_eq!(
        result
            .images
            .iter()
            .map(|image| image.data.as_str())
            .collect::<Vec<_>>(),
        ["YQ==", "Yg=="]
    );
    f.request.await.unwrap();
}

#[tokio::test]
async fn discovery_reserves_double_colons_for_provider_instances() {
    let body = json!({"data":[{"id":"vendor::chat"},{"id":"chat:latest"}]});
    for preset in ["custom", "github-copilot"] {
        let f = fixture(format!("{JSON}{body}"), String::new()).await;
        let models = f.endpoint.with_preset(preset).discover().await.unwrap();
        assert_eq!(models.iter().map(|m| m.id.as_str()).collect::<Vec<_>>(), [
            "chat:latest"
        ]);
        f.request.await.unwrap();
    }
}
