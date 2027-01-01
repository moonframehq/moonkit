use {
    super::*,
    async_trait::async_trait,
    moonkit_harness::{Approval, Host, RunnerEvent, ToolOutcome, Turn, run},
    moonkit_llm::{ContentPart, ReasoningEffort, ToolCall},
    moonkit_providers::{Protocol, Provider},
    std::sync::Arc,
    tokio::sync::Notify,
};

struct Double(Notify);

#[async_trait]
impl Host for Double {
    fn event(&self, event: RunnerEvent) {
        if let RunnerEvent::ToolCallStart { ref metadata, .. } = event {
            assert!(metadata.is_none());
        }
        if matches!(event,RunnerEvent::ThinkingText(ref text) if text=="plan") {
            self.0.notify_one();
        }
    }

    async fn sleep(&self, _: Duration) {
        panic!("unexpected retry")
    }

    async fn approve(&self, call: &ToolCall) -> Approval {
        assert!(call.metadata.is_none());
        assert_eq!(call.name, "double");
        assert_eq!(call.arguments, json!({"value":21}));
        Approval::Allow
    }

    async fn execute(&self, call: &ToolCall) -> ToolOutcome {
        assert!(call.metadata.is_none());
        ToolOutcome::Success(json!(42))
    }
}

struct Exchange {
    first: String,
    tail: String,
    answer: String,
}

fn build(base: &str, preset: &str) -> Provider {
    let endpoint = Endpoint::new("same-alias", base, Some("fixture"))
        .unwrap()
        .with_preset(preset);
    if preset == "anthropic" {
        endpoint
            .model("claude-sonnet-4")
            .with_effort(ReasoningEffort::Low)
    } else if preset == "openai-codex" {
        endpoint
            .with_codex_account("account")
            .unwrap()
            .model("gpt-5")
    } else {
        endpoint.model("gemini-2.5-flash")
    }
}

async fn exchange(preset: &str, parts: Exchange) -> Value {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}/v1", listener.local_addr().unwrap());
    let provider = build(&base, preset);
    let host = Double(Notify::new());
    let serve = async {
        let (mut socket, _) = listener.accept().await.unwrap();
        let (_, first) = read_request(&mut socket).await;
        assert_eq!(first["stream"], true);
        socket
            .write_all(format!("{SSE}{}", parts.first).as_bytes())
            .await
            .unwrap();
        // The second packet is unavailable until the real runner emits reasoning.
        host.0.notified().await;
        socket.write_all(parts.tail.as_bytes()).await.unwrap();
        drop(socket);
        let (mut socket, _) = listener.accept().await.unwrap();
        let (_, next) = read_request(&mut socket).await;
        socket
            .write_all(format!("{SSE}{}", parts.answer).as_bytes())
            .await
            .unwrap();
        next
    };
    let chat = ChatMessage::user_multimodal_named(
        vec![ContentPart::Text("read".into()), ContentPart::Image {
            media_type: "image/png".into(),
            data: "YWJj".into(),
        }],
        "Alice",
    );
    let mut turn = Turn::new(Arc::new(provider.clone()), vec![chat]);
    turn.tools = tools();
    let (request, reply) = timeout(Duration::from_secs(8), async {
        tokio::try_join!(
            async { Ok::<_, moonkit_harness::Error>(serve.await) },
            run(turn, &host)
        )
    })
    .await
    .expect("runner did not receive the first delta or send the follow-up")
    .unwrap();
    assert_eq!(reply.text, "42");
    assert_eq!(reply.tool_calls_made, 1);
    assert_eq!(reply.usage, Usage {
        input_tokens: 10,
        output_tokens: 6,
        cache_read_tokens: 3,
        cache_write_tokens: 2
    });
    let raw = request.to_string();
    assert!(!raw.contains("_moonkit"), "{raw}");
    assert!(raw.contains("YWJj") && raw.contains("42"));
    let persisted = serde_json::to_vec(&reply.messages).unwrap();
    let mut history: Vec<ChatMessage> = serde_json::from_slice(&persisted).unwrap();
    assert_eq!(
        provider.history_scope(),
        build(&base, preset).history_scope()
    );
    // An actual second listener and identical public identity cannot share
    // even a typed, serialized continuation without an explicit transfer.
    let other = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let foreign = build(
        &format!("http://{}/v1", other.local_addr().unwrap()),
        preset,
    );
    assert_ne!(provider.history_scope(), foreign.history_scope());
    tokio::select! {
        biased;
        result=foreign.complete(&history,&[])=>assert!(matches!(result,Err(Error::InvalidRequest(_)))),
        _=other.accept()=>panic!("foreign endpoint received a connection"),
    }
    // The runner's explicit transfer path preserves user images and the
    // tool result but remaps IDs and removes all provider-private fields.
    moonkit_harness::portable_history(&mut history);
    let receive = async {
        let (mut socket, _) = other.accept().await.unwrap();
        let (_, portable) = read_request(&mut socket).await;
        socket
            .write_all(format!("{SSE}{}", parts.answer).as_bytes())
            .await
            .unwrap();
        portable.to_string()
    };
    let (raw, events) = timeout(Duration::from_secs(5), async {
        tokio::join!(receive, foreign.stream(history).collect::<Vec<_>>())
    })
    .await
    .unwrap();
    assert!(
        matches!(events.last(), Some(StreamEvent::Done(_))),
        "{events:?}"
    );
    assert!(raw.contains("YWJj") && raw.contains("42"));
    for private in [
        "_moonkit",
        "plan",
        "opaque",
        "secret",
        "signature",
        r#""c1""#,
    ] {
        assert!(!raw.contains(private), "{raw}");
    }
    request
}

#[tokio::test]
async fn chat_signature_and_explicit_reasoning_survive_a_real_tool_turn() {
    for preset in ["custom", "gemini"] {
        let mut call = json!({"index":4,"id":"c1","thought_signature":null,"extra_content":{"google":{"thought_signature":"signature"}},"function":{"name":"double","arguments":"{\"value\":"}});
        let first_part = delta(json!({"tool_calls":[call]}));
        call["function"]["arguments"] = json!("21}");
        let usage = json!({"usage":{"prompt_tokens":15,"completion_tokens":6,"prompt_tokens_details":{"cached_tokens":3,"cache_write_tokens":2}}});
        let request = exchange(preset, Exchange {
            first: delta(json!({"reasoning_content":"plan"})),
            tail: first_part
                + &delta(json!({"tool_calls":[call]}))
                + &event(usage)
                + "data: [DONE]\n\n",
            answer: delta(json!({"content":"42"})) + "data: [DONE]\n\n",
        })
        .await;
        let msg = &request["messages"][1];
        let sent = &msg["tool_calls"][0];
        if preset == "custom" {
            assert_eq!(msg["reasoning_content"], "plan");
            assert_eq!(sent["thought_signature"], "signature");
        } else {
            assert_eq!(
                sent["extra_content"]["google"]["thought_signature"],
                "signature"
            );
            assert!(sent["thought_signature"].is_null());
        }
        assert_eq!(sent["id"], request["messages"][2]["tool_call_id"]);
    }
}

#[tokio::test]
async fn anthropic_replays_original_signed_and_redacted_blocks_before_tool_use() {
    let first = event(
        json!({"type":"message_start","message":{"usage":{"input_tokens":10,"cache_read_input_tokens":3,"cache_creation":{"ephemeral_5m_input_tokens":1,"ephemeral_1h_input_tokens":1}}}}),
    ) + &event(
        json!({"type":"content_block_start","index":0,"content_block":{"type":"thinking","thinking":""}}),
    ) + &event(
        json!({"type":"content_block_delta","index":0,"delta":{"type":"thinking_delta","thinking":"plan"}}),
    );
    let tail=[
        json!({"type":"content_block_delta","index":0,"delta":{"type":"signature_delta","signature":"opaque"}}),
        json!({"type":"content_block_delta","index":0,"delta":{"type":"signature_delta","signature":"-sig"}}),
        json!({"type":"content_block_stop","index":0}),
        json!({"type":"content_block_start","index":1,"content_block":{"type":"redacted_thinking","data":"secret"}}),
        json!({"type":"content_block_stop","index":1}),
        json!({"type":"content_block_start","index":2,"content_block":{"type":"tool_use","id":"c1","name":"double","input":{"value":21}}}),
        json!({"type":"content_block_stop","index":2}),
        json!({"type":"message_delta","usage":{"output_tokens":6}}),
        json!({"type":"message_stop"}),
    ].into_iter().map(event).collect();
    let answer =
        event(json!({"type":"content_block_delta","delta":{"type":"text_delta","text":"42"}}))
            + &event(json!({"type":"message_stop"}));
    let request = exchange("anthropic", Exchange {
        first,
        tail,
        answer,
    })
    .await;
    let blocks = &request["messages"][1]["content"];
    assert_eq!(
        blocks[0],
        json!({"type":"thinking","thinking":"plan","signature":"opaque-sig"})
    );
    assert_eq!(
        blocks[1],
        json!({"type":"redacted_thinking","data":"secret"})
    );
    assert_eq!(blocks[2]["type"], "tool_use");
    assert_eq!(
        blocks[2]["id"],
        request["messages"][2]["content"][0]["tool_use_id"]
    );
}

#[tokio::test]
async fn codex_replays_one_encrypted_reasoning_item_and_image() {
    let item = json!({"type":"reasoning","id":"rs_1","summary":[{"type":"summary_text","text":"plan"}],"encrypted_content":"opaque"});
    let call = json!({"type":"function_call","call_id":"c1","id":"fc_1","name":"double","arguments":"{\"value\":21}"});
    let first = event(
        json!({"type":"response.reasoning_summary_text.delta","output_index":0,"delta":"plan"}),
    );
    let tail = event(json!({"type":"response.output_item.done","output_index":0,"item":item}))
        + &event(json!({"type":"response.output_item.done","output_index":1,"item":call}))
        + &event(
            json!({"type":"response.completed","response":{"output":[item,call],"usage":{"input_tokens":15,"output_tokens":6,"input_tokens_details":{"cached_tokens":3,"cache_write_tokens":2}}}}),
        );
    let answer = event(json!({"type":"response.output_text.delta","delta":"42"}))
        + &event(json!({"type":"response.completed"}));
    let request = exchange("openai-codex", Exchange {
        first,
        tail,
        answer,
    })
    .await;
    let input = &request["input"];
    assert_eq!(input[0]["content"][1]["type"], "input_image");
    assert_eq!(input[1], item);
    assert_eq!(input[2]["type"], "function_call");
    assert_eq!(input[3]["type"], "function_call_output");
    assert_eq!(input[2]["call_id"], input[3]["call_id"]);
}

#[tokio::test]
async fn orphaned_signature_is_terminal() {
    let body = event(
        json!({"type":"content_block_delta","index":0,"delta":{"type":"text_delta","text":"partial"}}),
    ) + &event(
        json!({"type":"content_block_delta","index":0,"delta":{"type":"signature_delta","signature":"not-attached"}}),
    ) + &event(json!({"type":"message_stop"}));
    let f = fixture(format!("{SSE}{body}"), String::new()).await;
    let events = f
        .endpoint
        .with_protocol(Protocol::Anthropic)
        .model("test")
        .stream(vec![])
        .collect::<Vec<_>>()
        .await;
    assert!(matches!(events.as_slice(), [
        StreamEvent::Delta(_),
        StreamEvent::Error(Error::Protocol(_))
    ]));
}

#[tokio::test]
async fn signed_parallel_calls_survive_a_private_checkpoint() {
    let server = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}/v1", server.local_addr().unwrap());
    let serve = async {
        let (mut socket, _) = server.accept().await.unwrap();
        read_request(&mut socket).await;
        let body = json!({"content":[
            {"type":"thinking","thinking":" first ","signature":"s1","ignored":"discard"},
            {"type":"tool_use","id":"one","name":"double","input":{"value":21}},
            {"type":"thinking","thinking":"second","signature":"s2"},
            {"type":"tool_use","id":"two","name":"double","input":{"value":42}}
        ]});
        socket
            .write_all(format!("{JSON}{body}").as_bytes())
            .await
            .unwrap();
        drop(socket);
        let (mut socket, _) = server.accept().await.unwrap();
        let (_, request) = read_request(&mut socket).await;
        let body = json!({"content":[{"type":"text","text":"ok"}]});
        socket
            .write_all(format!("{JSON}{body}").as_bytes())
            .await
            .unwrap();
        request
    };
    let client = async {
        let first = build(&base, "anthropic")
            .complete(&[ChatMessage::user("calculate")], &tools())
            .await
            .unwrap();
        let checkpoint = serde_json::to_vec(&ChatMessage::from(&first)).unwrap();
        let history = [
            ChatMessage::user("calculate"),
            serde_json::from_slice(&checkpoint).unwrap(),
            ChatMessage::tool("one", "42"),
            ChatMessage::tool("two", "84"),
        ];
        build(&base, "anthropic")
            .complete(&history, &tools())
            .await
            .unwrap()
    };
    let (request, reply) = timeout(Duration::from_secs(5), async {
        tokio::join!(serve, client)
    })
    .await
    .unwrap();
    assert_eq!(reply.text.as_deref(), Some("ok"));
    let blocks = &request["messages"][1]["content"];
    assert_eq!(
        blocks[0],
        json!({"type":"thinking","thinking":" first ","signature":"s1"})
    );
    assert_eq!(blocks[1]["id"], "one");
    assert_eq!(blocks[2]["signature"], "s2");
    assert_eq!(blocks[3]["id"], "two");
    let results = &request["messages"][2]["content"];
    assert_eq!(results[0]["tool_use_id"], "one");
    assert_eq!(results[1]["tool_use_id"], "two");
    assert!(results[0]["cache_control"].is_null());
    assert_eq!(results[1]["cache_control"]["type"], "ephemeral");
}

#[test]
fn history_scope_tracks_the_account_and_route_across_token_refresh() {
    let scope = |alias: &str, token: &str, account: &str, model: &str| {
        Endpoint::new(alias, "http://127.0.0.1:1/v1", Some(token))
            .unwrap()
            .with_codex_account(account)
            .unwrap()
            .model(model)
            .history_scope()
            .unwrap()
    };
    let first = scope("a", "token1", "account1", "model1");
    assert_eq!(first, scope("a", "token2", "account1", "model1"));
    assert_ne!(first, scope("b", "token1", "account1", "model1"));
    assert_ne!(first, scope("a", "token1", "account2", "model1"));
    assert_ne!(first, scope("a", "token1", "account1", "model2"));
}

struct CheckArguments(std::sync::Mutex<Vec<Value>>);

#[async_trait]
impl Host for CheckArguments {
    fn event(&self, _: RunnerEvent) {}

    async fn sleep(&self, _: Duration) {
        panic!("unexpected retry")
    }

    async fn approve(&self, call: &ToolCall) -> Approval {
        self.0.lock().unwrap().push(call.arguments.clone());
        Approval::Allow
    }

    async fn execute(&self, call: &ToolCall) -> ToolOutcome {
        self.0.lock().unwrap().push(call.arguments.clone());
        ToolOutcome::Success(json!("ok"))
    }
}

#[tokio::test]
async fn stream_and_completion_normalize_arguments_before_approval() {
    use moonkit_harness::Delivery;
    let args = json!({"allow_tools":r#"["read_file"]"#,"limit":null,"empty":""}).to_string();
    let expected = json!({"allow_tools":["read_file"],"limit":null,"empty":null});
    let schema = json!({"name":"select","parameters":{"type":"object","properties":{
        "allow_tools":{"type":"array","items":{"type":"string"}},
        "limit":{"type":["integer","null"]},"empty":{"type":"null"}
    },"required":["allow_tools","limit","empty"]}});
    for delivery in [Delivery::Stream, Delivery::Complete] {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}/v1", listener.local_addr().unwrap());
        let model = Endpoint::new("alias", &base, Some("fixture"))
            .unwrap()
            .model("fixture-chat");
        let mut turn = Turn::new(Arc::new(model), vec![ChatMessage::user("select")]);
        turn.delivery = delivery;
        turn.tools = vec![schema.clone()];
        let host = CheckArguments(Default::default());
        let call =
            json!({"id":"c1","type":"function","function":{"name":"select","arguments":args}});
        let replies = match delivery {
            Delivery::Complete => [
                format!(
                    "{JSON}{}",
                    json!({"choices":[{"message":{"role":"assistant","tool_calls":[call]},"finish_reason":"tool_calls"}]})
                ),
                format!(
                    "{JSON}{}",
                    json!({"choices":[{"message":{"role":"assistant","content":"done"},"finish_reason":"stop"}]})
                ),
            ],
            Delivery::Stream => {
                let mut first = call;
                first["index"] = json!(3);
                let (start, end) = args.split_at(15);
                first["function"]["arguments"] = json!(start);
                let chunks = delta(json!({"tool_calls":[first]}))
                    + &delta(json!({"tool_calls":[{"index":3,"function":{"arguments":end}}]}))
                    + &event(json!({"choices":[{"finish_reason":"tool_calls"}]}));
                [
                    format!("{SSE}{chunks}data: [DONE]\n\n"),
                    format!("{SSE}{}data: [DONE]\n\n", delta(json!({"content":"done"}))),
                ]
            },
        };
        let serve = async {
            for reply in replies {
                let (mut socket, _) = listener.accept().await.unwrap();
                read_request(&mut socket).await;
                socket.write_all(reply.as_bytes()).await.unwrap();
            }
        };
        let (_, result) = timeout(Duration::from_secs(5), async {
            tokio::join!(serve, run(turn, &host))
        })
        .await
        .unwrap();
        assert_eq!(result.unwrap().text, "done");
        assert_eq!(
            *host.0.lock().unwrap(),
            [expected.clone(), expected.clone()],
            "{delivery:?}"
        );
    }
}
