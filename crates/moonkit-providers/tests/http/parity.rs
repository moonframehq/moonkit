use {
    super::*,
    moonkit_providers::{ModelCapabilities, Protocol},
};

#[tokio::test]
async fn responses_uses_flat_sorted_tools_with_explicit_schema_policy() {
    let optional = json!({"name":"alpha","parameters":{"type":"object","properties":{"label":{"type":"string"}}}});
    let mut definitions = tools();
    definitions.push(optional);
    for strict in [true, false] {
        let first = "event: response.output_text.delta\ndata: {\"delta\":\"hello\"}\n\n";
        let tail = "event: response.completed\ndata: {\"response\":{\"status\":\"completed\",\"usage\":{\"input_tokens\":12,\"input_tokens_details\":{\"cached_tokens\":3}}}}\n\n";
        let f = fixture(format!("{SSE}{first}"), tail.into()).await;
        let mut provider = f
            .endpoint
            .with_protocol(Protocol::Responses)
            .model("fixture");
        if !strict {
            provider = provider.with_strict_tools(false);
        }
        let mut stream = provider.stream_with_tools_and_options(
            vec![],
            definitions.clone(),
            AgentToolControls {
                tool_choice: Some(ToolChoice::Tool {
                    name: "alpha".into(),
                }),
                ..Default::default()
            },
        );
        assert!(
            matches!(timeout(Duration::from_secs(5),stream.next()).await.unwrap(), Some(StreamEvent::Delta(s)) if s=="hello")
        );
        f.gate.send(()).unwrap();
        assert!(matches!(
            stream.next().await,
            Some(StreamEvent::Done(Usage {
                input_tokens: 9,
                cache_read_tokens: 3,
                ..
            }))
        ));
        let (header, body) = f.request.await.unwrap();
        assert!(header.starts_with("post /v1/responses "));
        let tool = &body["tools"][0];
        assert_eq!(
            body["tool_choice"],
            json!({"type":"function","name":"alpha"})
        );
        assert_eq!(tool["name"], "alpha");
        assert!(tool.get("function").is_none());
        assert_eq!(tool["strict"], strict);
        let params = &tool["parameters"];
        if strict {
            assert_eq!(params["additionalProperties"], false);
            assert_eq!(params["required"], json!(["label"]));
            assert_eq!(
                params["properties"]["label"]["type"],
                json!(["string", "null"])
            );
        } else {
            assert_ne!(params["required"], json!(["label"]));
            assert_eq!(params["properties"]["label"]["type"], "string");
        }
    }
}

#[tokio::test]
async fn anthropic_preserves_input_schema_and_rejects_ambiguous_active_tools() {
    let reply = json!({"content":[{"type":"text","text":"ok"}]});
    let f = fixture(format!("{JSON}{reply}"), String::new()).await;
    let p = f.endpoint.with_preset("anthropic").model("claude-sonnet-4");
    let schema = json!({"type":"object","properties":{"tag":{"type":"string"}}});
    let mut defs = tools();
    defs.extend(tools());
    defs.push(json!({"name":"other","parameters":schema}));
    assert!(matches!(
        p.complete(&[], &defs).await,
        Err(Error::InvalidRequest(_))
    ));
    p.complete_with_options(&[], &defs, &AgentToolControls {
        active_tools: Some(vec!["other".into()]),
        tool_choice: Some(ToolChoice::Tool {
            name: "other".into(),
        }),
        ..Default::default()
    })
    .await
    .unwrap();
    let (_, body) = f.request.await.unwrap();
    assert_eq!(body["tool_choice"], json!({"type":"tool","name":"other"}));
    assert_eq!(
        body["tools"],
        json!([{"name":"other","description":"","input_schema":schema}])
    );
}

#[tokio::test]
async fn live_capabilities_keep_route_and_scoped_context() {
    for (preset, id, entry, context, vision, tools) in [
        (
            "anthropic",
            "claude-sonnet-4",
            json!({"max_input_tokens":102030,"capabilities":{"image_input":{"supported":false},"thinking":{"supported":true},"tools":true}}),
            102030,
            false,
            true,
        ),
        (
            "github-copilot",
            "gpt-5.6-sol",
            json!({"capabilities":{"limits":{"maxInputTokens":400000},"supports":{"vision":false,"tool_calls":false}}}),
            400000,
            false,
            false,
        ),
        (
            "openai-codex",
            "gpt-5.6-sol",
            json!({"context_window":0,"input_modalities":["text"],"capabilities":{"tools":true}}),
            372000,
            false,
            true,
        ),
        (
            "openrouter",
            "fixture",
            json!({"context_length":777,"architecture":{"input_modalities":["image","text"]},"supported_parameters":["temperature","reasoning"]}),
            777,
            true,
            false,
        ),
        (
            "custom",
            "fixture",
            json!({"context_length":1234,"capabilities":{"vision":true,"tools":false,"reasoning":true},"base_url":"http://should-never-be-followed.invalid","requires_responses_api":true}),
            1234,
            true,
            false,
        ),
    ] {
        let mut data = entry;
        data["id"] = json!(id);
        let f = fixture(format!("{JSON}{}", json!({"data":[data]})), String::new()).await;
        let mut endpoint = f.endpoint.with_preset(preset);
        if preset == "openai-codex" {
            endpoint = endpoint.with_codex_account("fixture-account").unwrap();
        }
        let model = endpoint.model(id);
        let caps = model.discover_capabilities().await.unwrap();
        let model = model.with_capabilities(caps);
        assert_eq!(model.context_window(), context, "{preset}");
        assert_eq!(model.supports_vision(), vision, "{preset}");
        assert_eq!(model.supports_tools(), tools, "{preset}");
        assert_eq!(caps.requires_responses_api, preset == "github-copilot");
        if matches!(preset, "anthropic" | "custom" | "openrouter") {
            assert!(caps.reasoning);
        }
        f.request.await.unwrap();
    }
    let reply =
        json!({"output":[{"type":"message","content":[{"type":"output_text","text":"ok"}]}]});
    let f = fixture(format!("{JSON}{reply}"), String::new()).await;
    let id = "gpt-5.6-sol";
    f.endpoint
        .with_preset("github-copilot")
        .model(id)
        .with_capabilities(ModelCapabilities::infer(id))
        .complete(&[], &[])
        .await
        .unwrap();
    assert!(
        f.request
            .await
            .unwrap()
            .0
            .starts_with("post /v1/responses ")
    );
}

#[tokio::test]
async fn probes_distinguish_low_token_budgets_from_failed_turns() {
    for (protocol, reply, ok) in [
        (
            Protocol::Responses,
            json!({"status":"failed","error":null,"output":[]}),
            false,
        ),
        (
            Protocol::Responses,
            json!({"status":"cancelled","output":[]}),
            false,
        ),
        (
            Protocol::Responses,
            json!({"status":"completed","output":[{"status":"in_progress"}]}),
            false,
        ),
        (
            Protocol::Responses,
            json!({"status":"incomplete","incomplete_details":{"reason":"max_output_tokens"},"output":[]}),
            true,
        ),
        (
            Protocol::ChatCompletions,
            json!({"choices":[{"message":{},"finish_reason":"length"}]}),
            true,
        ),
        (
            Protocol::ChatCompletions,
            json!({"choices":[{"message":{},"finish_reason":"error"}]}),
            false,
        ),
        (
            Protocol::Anthropic,
            json!({"content":[],"stop_reason":"max_tokens"}),
            true,
        ),
        (
            Protocol::Anthropic,
            json!({"content":[],"stop_reason":"refusal"}),
            false,
        ),
    ] {
        let f = fixture(format!("{JSON}{reply}"), String::new()).await;
        let result = f
            .endpoint
            .with_protocol(protocol)
            .model("fixture")
            .probe()
            .await;
        assert_eq!(result.is_ok(), ok, "{reply} got {result:?}");
        f.request.await.unwrap();
    }
}

#[tokio::test]
async fn context_interruption_survives_named_sse_json_and_probe() {
    let body = json!({"status":"incomplete","error":null,"incomplete_details":{"reason":"context_length_exceeded"},"output":[]});
    for name in ["", "event: response.incomplete\n"] {
        let failure = event(json!({"type":"response.incomplete","response":body}));
        let start = event(json!({"type":"response.output_text.delta","delta":"partial"}));
        let f = fixture(format!("{SSE}{start}{name}{failure}"), String::new()).await;
        let events = f
            .endpoint
            .with_preset("openai-codex")
            .with_codex_account("fixture-account")
            .unwrap()
            .model("gpt-5.6")
            .stream(vec![])
            .collect::<Vec<_>>()
            .await;
        assert!(
            matches!(events.as_slice(), [
                StreamEvent::Delta(_),
                StreamEvent::Error(Error::ContextLengthInterrupted)
            ]),
            "{events:?}"
        );
        f.request.await.unwrap();
    }
    for probe in [true, false] {
        let f = fixture(format!("{JSON}{body}"), String::new()).await;
        let model = f
            .endpoint
            .with_protocol(Protocol::Responses)
            .model("fixture");
        let result = if probe {
            model.probe().await
        } else {
            model.complete(&[], &[]).await.map(drop)
        };
        assert!(matches!(result, Err(Error::ContextLengthInterrupted)));
        f.request.await.unwrap();
    }
}

#[tokio::test]
async fn parallel_gemini_calls_keep_their_own_signature_and_reject_ambiguous_fragments() {
    let first = delta(json!({"tool_calls":[
        {"id":"one","function":{"name":"double","arguments":"{}"},"extra_content":{"google":{"thought_signature":"a"}}},
        {"id":"two","function":{"name":"double","arguments":"{}"},"metadata":{"thought_signature":"b"}}
    ]}));
    for invalid in [
        None,
        Some(json!({"function":{"arguments":" "}})),
        Some(json!({"index":1,"thought_signature":"a"})),
    ] {
        let suffix = invalid
            .as_ref()
            .map(|extra| delta(json!({"tool_calls":[extra]})))
            .unwrap_or_default();
        let f = fixture(
            format!("{SSE}{first}{suffix}data: [DONE]\n\n"),
            String::new(),
        )
        .await;
        let events = f
            .endpoint
            .with_preset("gemini")
            .model("fixture")
            .stream_with_tools(vec![], tools())
            .collect::<Vec<_>>()
            .await;
        if invalid.is_some() {
            assert!(matches!(
                events.last(),
                Some(StreamEvent::Error(Error::Protocol(_)))
            ));
            assert!(
                !events
                    .iter()
                    .any(|event| matches!(event, StreamEvent::ToolCallComplete { .. }))
            );
        } else {
            assert!(
                matches!(events.last(), Some(StreamEvent::Done(_))),
                "{events:?}"
            );
            let starts = events
                .iter()
                .filter_map(|event| {
                    let StreamEvent::ToolCallStart {
                        index,
                        id,
                        metadata: Some(meta),
                        ..
                    } = event
                    else {
                        return None;
                    };
                    Some((
                        *index,
                        id.as_str(),
                        meta["thought_signature"].as_str().unwrap(),
                    ))
                })
                .collect::<Vec<_>>();
            assert_eq!(starts, [(0, "one", "a"), (1, "two", "b")]);
        }
        f.request.await.unwrap();
    }
}

#[tokio::test]
async fn deepseek_separate_misses_and_hits_never_double_count_the_prompt() {
    for total in [None, Some(12)] {
        let first = delta(json!({"content":"hi"}))
            + &event(json!({"usage":{"prompt_cache_miss_tokens":8}}));
        let tail = event(
            json!({"usage":{"prompt_cache_hit_tokens":4,"prompt_tokens":total,"completion_tokens":3}}),
        ) + "data: [DONE]\n\n";
        let f = fixture(format!("{SSE}{first}"), tail).await;
        let p = f.endpoint.with_preset("deepseek").model("deepseek-chat");
        let mut stream = p.stream(vec![]);
        assert!(matches!(
            timeout(Duration::from_secs(5), stream.next())
                .await
                .unwrap(),
            Some(StreamEvent::Delta(_))
        ));
        f.gate.send(()).unwrap();
        assert!(matches!(
            stream.next().await,
            Some(StreamEvent::Done(Usage {
                input_tokens: 8,
                cache_read_tokens: 4,
                output_tokens: 3,
                cache_write_tokens: 0
            }))
        ));
        f.request.await.unwrap();
    }
}

#[tokio::test]
async fn anthropic_named_events_preserve_signature_fragments_and_last_usage() {
    let named = |name: &str, body: Value| format!("event: {name}\n{}", event(body));
    let first = named(
        "message_start",
        json!({"message":{"usage":{"input_tokens":4}}}),
    ) + &named(
        "content_block_start",
        json!({"index":0,"content_block":{"type":"thinking","thinking":""}}),
    ) + &named(
        "content_block_delta",
        json!({"index":0,"delta":{"thinking":"plan"}}),
    );
    let tail = named(
        "content_block_delta",
        json!({"index":0,"delta":{"signature":"opaque"}}),
    ) + &named("content_block_stop", json!({"index":0}))
        + &named(
            "content_block_start",
            json!({"index":4,"content_block":{"type":"tool_use","id":"c","name":"double","input":{}}}),
        )
        + &named(
            "content_block_delta",
            json!({"index":4,"delta":{"partial_json":"{\"value\":21}"}}),
        )
        + &named("content_block_stop", json!({"index":4}))
        + &named(
            "message_stop",
            json!({"stop_reason":"tool_use","usage":{"output_tokens":9,"cache_read_input_tokens":2}}),
        );
    let f = fixture(format!("{SSE}{first}"), tail).await;
    let p = f.endpoint.with_preset("anthropic").model("claude-sonnet-4");
    let mut stream = p.stream_with_tools(vec![], tools());
    assert!(
        matches!(timeout(Duration::from_secs(5),stream.next()).await.unwrap(),Some(StreamEvent::ReasoningDelta(text)) if text=="plan")
    );
    f.gate.send(()).unwrap();
    let events = stream.collect::<Vec<_>>().await;
    assert!(
        matches!(events.as_slice(),[
        StreamEvent::ToolCallStart{index:4,metadata:Some(meta),..},
        StreamEvent::ToolCallArgumentsDelta{index:4,delta},
        StreamEvent::ToolCallComplete{index:4},
        StreamEvent::Done(Usage{input_tokens:4,output_tokens:9,cache_read_tokens:2,..})
    ] if meta["_moonkit_blocks"][0]["signature"]=="opaque" && delta==r#"{"value":21}"#),
        "{events:?}"
    );
    f.request.await.unwrap();
}

#[tokio::test]
async fn inconsistent_stop_and_metadata_never_turn_partial_text_into_success() {
    let ambiguous = json!({"id":"call","thought_signature":"first","extra_content":{"google":{"thought_signature":"other"}},"function":{"name":"double","arguments":"{}"}});
    for (protocol, stream, reply) in [
        (
            Protocol::ChatCompletions,
            delta(json!({"content":"partial","tool_calls":[ambiguous]})) + "data: [DONE]\n\n",
            json!({"choices":[{"message":{"content":"partial","tool_calls":[ambiguous]}}]}),
        ),
        (
            Protocol::ChatCompletions,
            delta(json!({"content":"partial","function_call":{"name":"legacy"}}))
                + "data: [DONE]\n\n",
            json!({"choices":[{"message":{"content":"partial","function_call":{"name":"legacy"}}}]}),
        ),
        (
            Protocol::Anthropic,
            event(
                json!({"type":"content_block_start","content_block":{"type":"text","text":"partial"}}),
            ) + &event(json!({"type":"message_delta","delta":{"stop_reason":"tool_use"}}))
                + &event(json!({"type":"message_stop"})),
            json!({"content":[{"type":"text","text":"partial"}],"stop_reason":"tool_use"}),
        ),
        (
            Protocol::Anthropic,
            event(
                json!({"type":"content_block_start","content_block":{"type":"text","text":"partial"}}),
            ) + &event(json!({"type":"message_stop","stop_reason":"max_tokens"})),
            json!({"content":[{"type":"text","text":"partial"},{"type":"tool_use","id":"c","name":"double","input":false}]}),
        ),
        (
            Protocol::Responses,
            event(json!({"type":"response.output_text.delta","delta":"partial"}))
                + "event: response.completed\ndata: {\"status\":\"failed\"}\n\n",
            json!({"status":false,"output":[{"type":"message","content":[{"type":"output_text","text":"partial"}]}]}),
        ),
        (
            Protocol::Responses,
            event(json!({"type":"response.output_text.delta","delta":"partial"}))
                + "event: response.output_item.done\ndata: {\"type\":\"response.completed\"}\n\n",
            json!({"status":"incomplete","output":[]}),
        ),
    ] {
        let f = fixture(format!("{SSE}{stream}"), String::new()).await;
        let events = f
            .endpoint
            .with_protocol(protocol)
            .model("fixture")
            .stream_with_tools(vec![], tools())
            .collect::<Vec<_>>()
            .await;
        assert!(
            matches!(events.last(), Some(StreamEvent::Error(Error::Protocol(_)))),
            "{events:?}"
        );
        f.request.await.unwrap();
        let f = fixture(format!("{JSON}{reply}"), String::new()).await;
        let completion = f
            .endpoint
            .with_protocol(protocol)
            .model("fixture")
            .complete(&[], &tools())
            .await;
        assert!(
            matches!(completion, Err(Error::Protocol(_))),
            "{completion:?}"
        );
        f.request.await.unwrap();
    }
}

#[tokio::test]
async fn preset_tool_requests_follow_model_catalog_policies() {
    use moonkit_llm::{ReasoningEffort, ToolCall, ToolMode};
    let prior = ToolCall {
        name: "double".into(),
        id: "first".into(),
        arguments: json!({"value":21}),
        metadata: None,
        argument_diagnostic: None,
    };
    let messages = [
        ChatMessage::system("one"),
        ChatMessage::system("two"),
        ChatMessage::user_named("query", "sender"),
        ChatMessage::Assistant {
            content: None,
            reasoning: Some("prior".into()),
            tool_calls: vec![prior],
        },
        ChatMessage::tool("first", "42"),
    ];
    let mut definitions = tools();
    definitions[0]["parameters"]["properties"]["label"] = json!({"type":"string","enum":["x","y"]});
    for (preset, model) in [
        ("alibaba-coding", "qwen3"),
        ("fireworks", "accounts/fireworks/models/kimi-k2"),
        ("fireworks", "accounts/fireworks/models/llama"),
        ("gemini", "gemini-2.5-flash"),
        ("kimi-code", "kimi-k3"),
        ("minimax", "MiniMax-M3.1-Flash"),
        ("mistral", "mistral-large"),
        ("moonshot", "kimi-k3"),
        ("nearai", "fixture"),
        ("ollama", "qwen3"),
        ("openrouter", "fixture"),
        ("zai", "glm-5.3"),
        ("zai-code", "glm-5.2"),
    ] {
        let f = fixture(
            format!("{SSE}{}data: [DONE]\n\n", delta(json!({"content":"ok"}))),
            String::new(),
        )
        .await;
        let p = f
            .endpoint
            .with_preset(preset)
            .model(model)
            .with_effort(ReasoningEffort::Medium)
            .with_tool_mode(ToolMode::Native);
        let events = p
            .stream_with_tools(messages.to_vec(), definitions.clone())
            .collect::<Vec<_>>()
            .await;
        assert!(
            matches!(events.last(), Some(StreamEvent::Done(_))),
            "{model} {events:?}"
        );
        let (header, body) = f.request.await.unwrap();
        assert!(header.starts_with("post /v1/chat/completions "));
        let function = &body["tools"][0]["function"];
        let wire = body["messages"].as_array().unwrap();
        let user = wire.iter().find(|m| m["role"] == "user").unwrap();
        let assistant = wire.iter().find(|m| m["role"] == "assistant").unwrap();
        let kimi_router = preset == "fireworks" && model.contains("kimi");
        if preset == "nearai" {
            assert!(function.get("strict").is_none());
            assert!(body.get("reasoning_effort").is_none());
        } else {
            let strict = !kimi_router && !matches!(preset, "openrouter" | "gemini");
            assert_eq!(function["strict"], strict, "{model}");
        }
        if preset == "fireworks" {
            assert_eq!(
                function["parameters"]["properties"]["label"]["enum"],
                json!(["x", "y"])
            );
        }
        if matches!(preset, "kimi-code" | "moonshot") {
            assert_eq!(body["reasoning_effort"], "max");
        }
        if matches!(preset, "zai" | "zai-code") {
            assert_eq!(body["reasoning_effort"], "high");
            assert_eq!(body["thinking"]["type"], "enabled");
        }
        if kimi_router || matches!(preset, "moonshot" | "minimax" | "zai" | "zai-code") {
            assert_eq!(assistant["reasoning_content"], "prior", "{model}");
        }
        if matches!(preset, "mistral" | "minimax") {
            assert!(user.get("name").is_none());
        }
        if preset == "minimax" {
            assert_eq!(wire[0]["role"], "user");
            assert!(user["content"].as_str().unwrap().contains("one\n\ntwo"));
        }
        if matches!(preset, "alibaba-coding" | "ollama") {
            assert_eq!(wire[0]["content"], "one\n\ntwo");
            assert_eq!(wire[1]["role"], "user");
        }
    }
}
