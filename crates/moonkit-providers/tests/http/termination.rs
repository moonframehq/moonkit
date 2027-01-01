use {super::*, moonkit_providers::Protocol};

async fn collect(protocol: Protocol, body: String) -> Vec<StreamEvent> {
    let f = fixture(format!("{SSE}{body}"), String::new()).await;
    let events = f
        .endpoint
        .with_protocol(protocol)
        .model("fixture")
        .stream_with_tools(vec![], tools())
        .collect()
        .await;
    f.request.await.unwrap();
    events
}

fn assert_interrupted(events: &[StreamEvent]) {
    assert!(
        matches!(events.last(), Some(StreamEvent::Error(_))),
        "{events:?}"
    );
    assert!(
        !events.iter().any(|e| matches!(
            e,
            StreamEvent::ToolCallComplete { .. } | StreamEvent::Done(_)
        )),
        "{events:?}"
    );
}

fn item(id: &str, args: &str) -> Value {
    json!({"type":"function_call","name":"double","call_id":id,"id":format!("item_{id}"),"arguments":args})
}

#[tokio::test]
async fn terminal_response_recovers_whole_calls_and_only_missing_argument_suffixes() {
    let first = item("first", r#"{"value":21}"#);
    let other = item("other", r#"{"value":7}"#);
    let body = event(
        json!({"type":"response.output_item.added","output_index":5,"item":item("first","")}),
    ) + &event(
        json!({"type":"response.function_call_arguments.delta","item_id":"item_first","delta":"{\"value\":"}),
    ) + &event(
        json!({"type":"response.function_call_arguments.done","output_index":5,"arguments":first["arguments"]}),
    ) + &event(
        json!({"type":"response.output_item.done","output_index":5,"item":first}),
    ) + &event(
        json!({"type":"response.completed","response":{"status":"completed","output":[first,other],"usage":{"input_tokens":8,"output_tokens":3}}}),
    );
    let f = fixture(format!("{SSE}{body}"), String::new()).await;
    let model = f
        .endpoint
        .with_codex_account("fixture-account")
        .unwrap()
        .model("test");
    let response = model.complete(&[], &tools()).await.unwrap();
    let mut calls = response
        .tool_calls
        .iter()
        .map(|c| (c.id.as_str(), c.arguments["value"].as_i64()))
        .collect::<Vec<_>>();
    calls.sort_unstable();
    assert_eq!(calls, [("first", Some(21)), ("other", Some(7))]);
    assert_eq!(response.usage.input_tokens, 8);
    f.request.await.unwrap();
}

#[tokio::test]
async fn responses_final_only_text_reasoning_and_arguments_appear_once() {
    let msg = json!({"type":"message","content":[{"type":"output_text","text":"answer"}]});
    let reasoning = json!({"type":"reasoning","summary":[{"type":"summary_text","text":"plan"}]});
    let call = item("a", "{}");
    let body = event(json!({"type":"response.output_item.done","output_index":0,"item":reasoning}))
        + &event(json!({"type":"response.output_item.done","output_index":1,"item":msg}))
        + &event(json!({"type":"response.output_item.done","output_index":2,"item":call}))
        + &event(json!({"type":"response.completed","response":{"output":[reasoning,msg,call]}}));
    let events = collect(Protocol::Responses, body).await;
    assert!(
        matches!(events.as_slice(),[
        StreamEvent::ReasoningDelta(reasoning),StreamEvent::Delta(text),
        StreamEvent::ToolCallStart{index:2,..},StreamEvent::ToolCallArgumentsDelta{index:2,delta},
        StreamEvent::ToolCallComplete{index:2},StreamEvent::Done(_)
    ] if text=="answer" && reasoning=="plan" && delta=="{}"),
        "{events:?}"
    );
}

#[tokio::test]
async fn a_tool_end_is_provisional_until_the_entire_turn_succeeds() {
    let start = event(
        json!({"type":"response.output_item.added","output_index":0,"item":item("a","")}),
    ) + &event(
        json!({"type":"response.function_call_arguments.done","output_index":0,"arguments":"{}"}),
    );
    for ending in [
        String::new(),
        event(json!({"type":"response.failed"})),
        event(json!({"type":"response.completed","response":{"status":"incomplete"}})),
        event(json!({"error":{"code":"server_error"}}))
            + &event(json!({"type":"response.completed"})),
        event(
            json!({"type":"response.output_item.done","output_index":0,"item":item("a","{\"other\":true}")}),
        ) + &event(json!({"type":"response.completed"})),
    ] {
        assert_interrupted(&collect(Protocol::Responses, start.clone() + &ending).await);
    }
    let start = event(
        json!({"type":"content_block_start","index":3,"content_block":{"type":"tool_use","id":"a","name":"double","input":{}}}),
    ) + &event(json!({"type":"content_block_stop","index":3}));
    for ending in [
        String::new(),
        event(json!({"type":"message_delta","delta":{"stop_reason":"max_tokens"}}))
            + &event(json!({"type":"message_stop"})),
    ] {
        assert_interrupted(&collect(Protocol::Anthropic, start.clone() + &ending).await);
    }
}

#[tokio::test]
async fn anthropic_inline_content_and_input_survive_without_deltas() {
    let body = event(
        json!({"type":"content_block_start","index":1,"content_block":{"type":"text","text":"answer"}}),
    ) + &event(json!({"type":"content_block_stop","index":1}))
        + &event(
            json!({"type":"content_block_start","index":3,"content_block":{"type":"tool_use","id":"a","name":"double","input":{"value":9}}}),
        )
        + &event(json!({"type":"content_block_stop","index":3}))
        + &event(json!({"type":"message_stop"}));
    let events = collect(Protocol::Anthropic, body).await;
    assert!(
        matches!(events.as_slice(), [
        StreamEvent::Delta(text),StreamEvent::ToolCallStart{index:3,..},
        StreamEvent::ToolCallArgumentsDelta{index:3,delta},StreamEvent::ToolCallComplete{index:3},StreamEvent::Done(_)
    ] if text=="answer" && delta==r#"{"value":9}"#),
        "{events:?}"
    );
}

#[tokio::test]
async fn explicit_error_events_and_malformed_or_duplicate_calls_are_terminal() {
    let tool = |i: u32, args: &str| {
        delta(
            json!({"tool_calls":[{"index":i,"id":"same","function":{"name":"double","arguments":args}}]}),
        )
    };
    for body in [
        delta(json!({"content":"partial"}))
            + "event: error\ndata: {\"type\":\"rate_limit_error\"}\n\n",
        delta(json!({"content":"partial"})) + &event(json!({"type":"error","code":"server_error"})),
        tool(0, "{invalid}"),
        tool(0, "{}") + &tool(1, "{}"),
        delta(json!({"content":"partial"}))
            + &delta(json!({"tool_calls":[{"index":1,"id":"orphan"}]})),
    ] {
        assert_interrupted(&collect(Protocol::ChatCompletions, body + "data: [DONE]\n\n").await);
    }
}

#[tokio::test]
async fn partial_usage_snapshots_preserve_input_and_cache_buckets() {
    let body =
        event(json!({"usage":{"prompt_tokens":12,"prompt_tokens_details":{"cached_tokens":4}}}))
            + &delta(json!({"content":"answer"}))
            + &event(json!({"usage":{"completion_tokens":6}}))
            + "data: [DONE]\n\n";
    let events = collect(Protocol::ChatCompletions, body).await;
    assert!(
        matches!(
            events.last(),
            Some(StreamEvent::Done(Usage {
                input_tokens: 8,
                cache_read_tokens: 4,
                output_tokens: 6,
                ..
            }))
        ),
        "{events:?}"
    );
}

#[tokio::test]
async fn nonstream_completions_cannot_hide_unidentified_duplicate_or_interrupted_calls() {
    let call = json!({"id":"call","function":{"name":"double","arguments":"{}"}});
    for (protocol, reply) in [
        (
            Protocol::ChatCompletions,
            json!({"choices":[{"message":{"content":"text","tool_calls":[{"function":{"name":"double","arguments":"{}"}}]}}]}),
        ),
        (
            Protocol::ChatCompletions,
            json!({"choices":[{"message":{"tool_calls":[call,call]}}]}),
        ),
        (
            Protocol::Anthropic,
            json!({"content":[{"type":"tool_use","name":"double","input":{}}]}),
        ),
        (
            Protocol::Anthropic,
            json!({"stop_reason":"pause_turn","content":[{"type":"text","text":"partial"}]}),
        ),
        (
            Protocol::Responses,
            json!({"output":[{"type":"function_call","arguments":"{}","call_id":"id","name":"double","status":"incomplete"}]}),
        ),
    ] {
        let f = fixture(format!("{JSON}{reply}"), String::new()).await;
        let result = f
            .endpoint
            .with_protocol(protocol)
            .model("fixture")
            .complete(&[], &tools())
            .await;
        assert!(matches!(result, Err(Error::Protocol(_))), "{reply}");
        f.request.await.unwrap();
    }
}

#[tokio::test]
async fn paused_anthropic_turn_is_not_final() {
    let data = event(
        json!({"type":"content_block_start","content_block":{"type":"text","text":"partial"}}),
    ) + &event(json!({"type":"message_delta","delta":{"stop_reason":"pause_turn"}}))
        + &event(json!({"type":"message_stop"}));
    assert_interrupted(&collect(Protocol::Anthropic, data).await);
}

#[tokio::test]
async fn sparse_final_items_must_match_the_announced_identity() {
    let start =
        event(json!({"type":"response.output_item.added","output_index":6,"item":item("one","")}));
    let done = event(json!({"type":"response.completed","response":{"status":"completed"}}));
    for (id, valid) in [("item_one", true), ("other", false)] {
        let finish = event(
            json!({"type":"response.output_item.done","item":{"type":"function_call","id":id,"arguments":"{}"}}),
        );
        let events = collect(Protocol::Responses, format!("{start}{finish}{done}")).await;
        if !valid {
            assert_interrupted(&events);
            continue;
        }
        assert!(matches!(events.as_slice(), [
            StreamEvent::ToolCallStart { index: 6, .. },
            StreamEvent::ToolCallArgumentsDelta { index: 6, .. },
            StreamEvent::ToolCallComplete { index: 6 },
            StreamEvent::Done(_)
        ]));
    }
}

#[tokio::test]
async fn terminal_text_snapshots_fill_only_the_missing_suffix() {
    let body = [
        json!({"type":"response.reasoning_summary_text.delta","delta":"pl"}),
        json!({"type":"response.reasoning_summary_text.done","text":"plan"}),
        json!({"type":"response.output_text.delta","output_index":1,"delta":"hel"}),
        json!({"type":"response.output_text.done","output_index":1,"text":"hello"}),
        json!({"type":"response.completed","response":{"output":[
            {"type":"reasoning","summary":[{"type":"summary_text","text":"plan"}]},
            {"type":"message","content":[{"type":"output_text","text":"hello!"}]}
        ]}}),
    ]
    .into_iter()
    .map(event)
    .collect();
    let events = collect(Protocol::Responses, body).await;
    assert!(
        matches!(events.as_slice(),[
        StreamEvent::ReasoningDelta(a), StreamEvent::ReasoningDelta(b),
        StreamEvent::Delta(c), StreamEvent::Delta(d), StreamEvent::Delta(e),
        StreamEvent::Done(_)
    ] if (a.as_str(),b.as_str(),c.as_str(),d.as_str(),e.as_str())==("pl","an","hel","lo","!")),
        "{events:?}"
    );
}

#[tokio::test]
async fn conflicting_or_malformed_fragments_never_release_a_tool() {
    let start = event(json!({"type":"response.output_text.delta","delta":"yes"}))
        + &event(
            json!({"type":"response.output_item.added","output_index":1,"item":item("c","{}")}),
        );
    for bad in [
        json!({"type":"response.output_text.done","text":"no"}),
        json!({"type":"response.output_text.delta","delta":false}),
        json!({"type":"response.function_call_arguments.delta","output_index":1,"delta":{}}),
        json!({"type":"response.function_call_arguments.delta","output_index":-1,"delta":""}),
        json!({"type":"response.completed","response":{"output":{}}}),
    ] {
        let body = start.clone() + &event(bad) + &event(json!({"type":"response.completed"}));
        assert_interrupted(&collect(Protocol::Responses, body).await);
    }
    let start = delta(
        json!({"tool_calls":[{"index":0,"id":"c","function":{"name":"double","arguments":"{}"}}]}),
    );
    for bad in [
        json!({"tool_calls":{}}),
        json!({"tool_calls":[{"index":0,"function":{"arguments":{}}}]}),
        json!({"tool_calls":[{"index":-1,"function":{"arguments":""}}]}),
        json!({"tool_calls":[{"index":0,"thought_signature":{}}]}),
        json!({"tool_calls":[{"index":0,"id":"new"}]}),
        json!({"tool_calls":[{"index":0,"function":{"name":"unexpected"}}]}),
        json!({"tool_calls":[{"index":0,"thought_signature":"late"}]}),
    ] {
        assert_interrupted(
            &collect(
                Protocol::ChatCompletions,
                start.clone() + &delta(bad) + "data: [DONE]\n\n",
            )
            .await,
        );
    }
    let body = event(
        json!({"type":"content_block_start","index":1,"content_block":{"type":"tool_use","id":"c","name":"double","input":{}}}),
    ) + &event(
        json!({"type":"content_block_delta","index":1,"delta":{"type":"input_json_delta","partial_json":null}}),
    ) + &event(json!({"type":"content_block_stop","index":1}))
        + &event(json!({"type":"message_stop"}));
    assert_interrupted(&collect(Protocol::Anthropic, body).await);
}

#[tokio::test]
async fn conflicting_or_late_encrypted_metadata_cannot_be_reassigned() {
    let block = |value: &str| {
        event(
            json!({"type":"response.output_item.done","output_index":0,"item":{"type":"reasoning","encrypted_content":value}}),
        )
    };
    let call = event(
        json!({"type":"response.output_item.added","output_index":1,"item":item("call","{}")}),
    );
    for prefix in [String::new(), block("opaque")] {
        let body =
            prefix + &call + &block("different") + &event(json!({"type":"response.completed"}));
        assert_interrupted(&collect(Protocol::Responses, body).await);
    }
}

#[tokio::test]
async fn malformed_or_unfinished_status_never_commits_buffered_tool_arguments() {
    let chat = delta(
        json!({"tool_calls":[{"index":0,"id":"call","function":{"name":"double","arguments":"{}"}}]}),
    ) + &event(json!({"choices":[{"delta":{},"finish_reason":false}]}))
        + "data: [DONE]\n\n";
    assert_interrupted(&collect(Protocol::ChatCompletions, chat).await);

    let messages = event(
        json!({"type":"content_block_start","index":0,"content_block":{"type":"tool_use","id":"call","name":"double","input":{}}}),
    ) + &event(json!({"type":"content_block_stop","index":0}))
        + &event(json!({"type":"message_delta","delta":{"stop_reason":true}}))
        + &event(json!({"type":"message_stop"}));
    assert_interrupted(&collect(Protocol::Anthropic, messages).await);

    let mut open = item("call", "");
    open["status"] = json!("in_progress");
    let start = event(json!({"type":"response.output_item.added","output_index":0,"item":open}))
        + &event(
            json!({"type":"response.function_call_arguments.delta","output_index":0,"delta":"{}"}),
        );
    for end in [
        json!({"type":"response.completed","response":{"status":true}}),
        json!({"type":"response.output_item.done","output_index":0,"item":open}),
        json!({"type":"response.completed","response":{"output":[open]}}),
    ] {
        let body = start.clone() + &event(end) + &event(json!({"type":"response.completed"}));
        assert_interrupted(&collect(Protocol::Responses, body).await);
    }
    open["status"] = json!("completed");
    let body = start + &event(json!({"type":"response.completed","response":{"output":[open]}}));
    let events = collect(Protocol::Responses, body).await;
    assert!(
        matches!(events.last(), Some(StreamEvent::Done(_))),
        "{events:?}"
    );
}

#[tokio::test]
async fn terminal_output_must_confirm_each_announced_call_once() {
    let a = item("a", "{}");
    let b = item("b", "{}");
    let start = event(json!({"type":"response.output_item.added","output_index":0,"item":a}))
        + &event(json!({"type":"response.output_item.added","output_index":4,"item":b}));
    for output in [
        json!([]),
        json!([a]),
        json!([a, a]),
        json!([a, b, b]),
        json!([a,b,{"type":"message","id":"item_b"}]),
        json!([a,{"type":"function_call","id":"item_b","call_id":123}]),
        json!([{"type":"message","content":[]},b]),
        json!([{"type":"function_call","arguments":"{}"},b]),
        json!([{"type":"function_call","call_id":"a","id":"item_b"},b]),
    ] {
        let body = start.clone()
            + &event(json!({"type":"response.completed","response":{"output":output}}));
        assert_interrupted(&collect(Protocol::Responses, body).await);
    }
    let replaced = start.clone()
        + &event(
            json!({"type":"response.output_item.done","output_index":0,"item":{"type":"message","content":[]}}),
        )
        + &event(json!({"type":"response.completed"}));
    assert_interrupted(&collect(Protocol::Responses, replaced).await);
    let body = start + &event(json!({"type":"response.completed","output":[b,a]}));
    let events = collect(Protocol::Responses, body).await;
    assert!(
        matches!(events.as_slice(), [
            ..,
            StreamEvent::ToolCallComplete { index: 0 },
            StreamEvent::ToolCallComplete { index: 4 },
            StreamEvent::Done(_)
        ]),
        "{events:?}"
    );
}
