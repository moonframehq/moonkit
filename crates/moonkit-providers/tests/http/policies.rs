use {
    super::*,
    moonkit_llm::{ReasoningEffort, ToolCall, ToolMode},
    moonkit_providers::Protocol,
};

async fn chat_fixture() -> Fixture {
    let reply = json!({"choices":[{"message":{"role":"assistant","content":"ok"}}]});
    fixture(format!("{JSON}{reply}"), String::new()).await
}

#[tokio::test]
async fn probes_bound_generation_disable_thinking_and_reject_catalog_only_servers() {
    let f = chat_fixture().await;
    f.endpoint
        .with_preset("deepseek")
        .model("fixture")
        .with_effort(ReasoningEffort::High)
        .probe()
        .await
        .unwrap();
    let (headers, body) = f.request.await.unwrap();
    assert!(headers.starts_with("post /v1/chat/completions "));
    assert_eq!(body["stream"], false);
    assert_eq!(body["max_tokens"], 1);
    assert!(body.get("thinking").is_none());
    assert!(body.get("reasoning_effort").is_none());

    let f = fixture(format!("{JSON}{}", json!({"output":[]})), String::new()).await;
    f.endpoint
        .with_protocol(Protocol::Responses)
        .model("fixture")
        .probe()
        .await
        .unwrap();
    let (headers, body) = f.request.await.unwrap();
    assert!(headers.starts_with("post /v1/responses "));
    assert_eq!(body["max_output_tokens"], 16);

    let f = fixture(
        format!("{JSON}{}", json!({"data":[{"id":"fixture"}]})),
        String::new(),
    )
    .await;
    assert!(matches!(
        f.endpoint.model("fixture").probe().await,
        Err(Error::EmptyStream)
    ));
}

#[tokio::test]
async fn provider_presets_shape_tool_history_without_changing_instance_identity() {
    for (preset, id) in [
        ("gemini", "gemini-2.5-flash"),
        ("deepseek", "deepseek-v4"),
        ("nearai", "fixture"),
    ] {
        let f = chat_fixture().await;
        let provider = f
            .endpoint
            .with_preset(preset)
            .model(id)
            .with_effort(ReasoningEffort::High)
            .with_tool_mode(ToolMode::Native);
        assert_eq!(provider.name(), "alias");
        let call = ToolCall {
            id: "id/7".into(),
            name: "double".into(),
            arguments: json!({"value":21}),
            argument_diagnostic: None,
            metadata: Some(
                [("thought_signature".into(), json!("opaque"))]
                    .into_iter()
                    .collect(),
            ),
        };
        let history = [
            ChatMessage::user("calculate"),
            ChatMessage::Assistant {
                content: None,
                reasoning: Some("plan".into()),
                tool_calls: vec![call],
            },
            ChatMessage::tool("id/7", "42"),
        ];
        provider.complete(&history, &tools()).await.unwrap();
        let (_, body) = f.request.await.unwrap();
        let assistant = &body["messages"][1];
        let sent = &assistant["tool_calls"][0];
        assert_eq!(sent["id"], body["messages"][2]["tool_call_id"]);
        assert_ne!(sent["id"], "id/7");
        match preset {
            "gemini" => assert_eq!(
                sent["extra_content"]["google"]["thought_signature"],
                "opaque"
            ),
            "deepseek" => {
                assert_eq!(assistant["reasoning_content"], "plan");
                assert_eq!(body["thinking"]["type"], "enabled");
                assert_eq!(body["reasoning_effort"], "high");
            },
            _ => {
                assert!(body["tools"][0]["function"].get("strict").is_none());
                assert!(body.get("reasoning_effort").is_none());
            },
        }
    }
}

#[tokio::test]
async fn kimi_device_headers_are_specific_to_oauth_grants() {
    for oauth in [true, false] {
        let f = chat_fixture().await;
        let mut endpoint = f.endpoint.with_preset("kimi-code");
        if oauth {
            endpoint = endpoint.with_kimi_device_id("test-device").unwrap();
        }
        endpoint
            .model("kimi")
            .with_effort(ReasoningEffort::Low)
            .complete(&[ChatMessage::user("hello")], &[])
            .await
            .unwrap();
        let (headers, body) = f.request.await.unwrap();
        assert_eq!(headers.contains("x-msh-device-id: test-device"), oauth);
        assert_eq!(body["reasoning_effort"], "max");
    }
}

#[tokio::test]
async fn cache_breakpoints_follow_openrouter_anthropic_retention() {
    use moonkit_llm::CacheRetention;
    for retention in [CacheRetention::Short, CacheRetention::None] {
        let f = chat_fixture().await;
        let provider = f
            .endpoint
            .with_preset("openrouter")
            .model("anthropic/claude-sonnet-4")
            .with_cache_retention(retention);
        provider
            .complete(
                &[
                    ChatMessage::system("instructions"),
                    ChatMessage::user("hello"),
                ],
                &[],
            )
            .await
            .unwrap();
        let (_, body) = f.request.await.unwrap();
        for message in body["messages"].as_array().unwrap() {
            match retention {
                CacheRetention::Short | CacheRetention::Long => {
                    assert_eq!(message["content"][0]["cache_control"]["type"], "ephemeral")
                },
                CacheRetention::None => assert!(message["content"].is_string()),
            }
        }
    }
}
