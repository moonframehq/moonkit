use moonkit_llm::*;
// ── ChatMessage constructors ─────────────────────────────────────

#[test]
fn system_message() {
    let msg = ChatMessage::system("You are helpful.");
    assert!(matches!(msg, ChatMessage::System { content } if content == "You are helpful."));
}

#[test]
fn user_message_text() {
    let msg = ChatMessage::user("Hello");
    assert!(matches!(msg, ChatMessage::User { content: UserContent::Text(t), .. } if t == "Hello"));
}

#[test]
fn assistant_message_text() {
    let msg = ChatMessage::assistant("Hi there");
    assert!(
        matches!(msg, ChatMessage::Assistant { content: Some(t), tool_calls, .. } if t == "Hi there" && tool_calls.is_empty())
    );
}

#[test]
fn tool_message() {
    let msg = ChatMessage::tool("call_1", "result");
    assert!(
        matches!(msg, ChatMessage::Tool { tool_call_id, content } if tool_call_id == "call_1" && content == "result")
    );
}

#[test]
fn decode_tool_call_arguments_parses_json_string() {
    let arguments = serde_json::json!("{\"cmd\":\"ls\"}");

    let decoded = decode_tool_call_arguments(Some(&arguments));

    assert_eq!(decoded, serde_json::json!({"cmd": "ls"}));
}

#[test]
fn decode_tool_call_arguments_preserves_native_json() {
    let arguments = serde_json::json!({"cmd": "ls"});

    let decoded = decode_tool_call_arguments(Some(&arguments));

    assert_eq!(decoded, arguments);
}

#[test]
fn decode_tool_call_arguments_repairs_malformed_json_string() {
    let decoded = decode_tool_call_arguments_from_str(r#"{"command":"git status""#);

    assert_eq!(
        decoded.arguments,
        serde_json::json!({"command": "git status"})
    );
    let diagnostic = decoded.diagnostic.unwrap();
    assert_eq!(diagnostic.source, ToolCallArgumentSource::RepairedString);
    assert!(diagnostic.parse_error.is_some());
}

#[test]
fn decode_tool_call_arguments_preserves_empty_string_diagnostic() {
    let decoded = decode_tool_call_arguments_from_str("");

    assert_eq!(decoded.arguments, serde_json::json!({}));
    let diagnostic = decoded.diagnostic.unwrap();
    assert_eq!(diagnostic.source, ToolCallArgumentSource::EmptyString);
    assert_eq!(diagnostic.raw_len, Some(0));
}

#[test]
fn decode_tool_call_arguments_preserves_unrecoverable_string_diagnostic() {
    let decoded = decode_tool_call_arguments_from_str("not json at all");

    assert_eq!(decoded.arguments, serde_json::json!({}));
    let diagnostic = decoded.diagnostic.unwrap();
    assert_eq!(diagnostic.source, ToolCallArgumentSource::MalformedString);
    assert!(diagnostic.parse_error.is_some());
    assert_eq!(diagnostic.raw_preview.as_deref(), Some("not json at all"));
}

#[test]
fn usage_saturating_add_assign_preserves_all_fields() {
    let mut total = Usage {
        input_tokens: 10,
        output_tokens: 20,
        cache_read_tokens: 30,
        cache_write_tokens: 40,
    };

    total.saturating_add_assign(&Usage {
        input_tokens: 1,
        output_tokens: 2,
        cache_read_tokens: 3,
        cache_write_tokens: 4,
    });

    assert_eq!(total.input_tokens, 11);
    assert_eq!(total.output_tokens, 22);
    assert_eq!(total.cache_read_tokens, 33);
    assert_eq!(total.cache_write_tokens, 44);
}

#[test]
fn usage_normalizes_inclusive_input_into_exclusive_buckets() {
    let usage = Usage::from_input_tokens(InputTokenAccounting::Inclusive, 1_000, 50, 800, 20);

    assert_eq!(usage.input_tokens, 180);
    assert_eq!(usage.cache_read_tokens, 800);
    assert_eq!(usage.cache_write_tokens, 20);
}

#[test]
fn usage_preserves_anthropic_exclusive_input() {
    let usage = Usage::from_input_tokens(InputTokenAccounting::Exclusive, 180, 50, 800, 20);

    assert_eq!(usage.input_tokens, 180);
    assert_eq!(usage.cache_read_tokens, 800);
    assert_eq!(usage.cache_write_tokens, 20);
}

// ── to_openai_value ──────────────────────────────────────────────

#[test]
fn to_openai_system() {
    let val = ChatMessage::system("sys").to_openai_value();
    assert_eq!(val["role"], "system");
    assert_eq!(val["content"], "sys");
}

#[test]
fn to_openai_user_text() {
    let val = ChatMessage::user("hi").to_openai_value();
    assert_eq!(val["role"], "user");
    assert_eq!(val["content"], "hi");
}

#[test]
fn to_openai_user_multimodal() {
    let msg = ChatMessage::user_multimodal(vec![
        ContentPart::Text("describe".into()),
        ContentPart::Image {
            media_type: "image/png".into(),
            data: "abc123".into(),
        },
    ]);
    let val = msg.to_openai_value();
    assert_eq!(val["role"], "user");
    let content = val["content"].as_array().unwrap();
    assert_eq!(content.len(), 2);
    assert_eq!(content[0]["type"], "text");
    assert_eq!(content[1]["type"], "image_url");
    assert!(
        content[1]["image_url"]["url"]
            .as_str()
            .unwrap()
            .starts_with("data:image/png;base64,")
    );
}

#[test]
fn to_openai_assistant_text() {
    let val = ChatMessage::assistant("hello").to_openai_value();
    assert_eq!(val["role"], "assistant");
    assert_eq!(val["content"], "hello");
    assert!(val.get("tool_calls").is_none());
}

#[test]
fn to_openai_assistant_with_tools() {
    let msg = ChatMessage::assistant_with_tools(Some("thinking".into()), vec![ToolCall {
        id: "call_1".into(),
        name: "exec".into(),
        arguments: serde_json::json!({"cmd": "ls"}),
        argument_diagnostic: None,
        metadata: None,
    }]);
    let val = msg.to_openai_value();
    assert_eq!(val["role"], "assistant");
    assert_eq!(val["content"], "thinking");
    let tcs = val["tool_calls"].as_array().unwrap();
    assert_eq!(tcs.len(), 1);
    assert_eq!(tcs[0]["id"], "call_1");
    assert_eq!(tcs[0]["function"]["name"], "exec");
}

#[test]
fn to_openai_tool() {
    let val = ChatMessage::tool("call_1", "output").to_openai_value();
    assert_eq!(val["role"], "tool");
    assert_eq!(val["tool_call_id"], "call_1");
    assert_eq!(val["content"], "output");
}

// ── values_to_chat_messages ──────────────────────────────────────

// ── Sender name tests ─────────────────────────────────────────────

#[test]
fn user_named_constructor() {
    let msg = ChatMessage::user_named("hello", "Alice");
    let ChatMessage::User {
        content: UserContent::Text(t),
        name,
    } = msg
    else {
        panic!("expected User message");
    };

    assert_eq!(t, "hello");
    assert_eq!(name.as_deref(), Some("Alice"));
}

#[test]
fn user_multimodal_named_constructor() {
    let msg = ChatMessage::user_multimodal_named(vec![ContentPart::Text("hi".into())], "Bob");
    let ChatMessage::User {
        content: UserContent::Multimodal(_),
        name,
    } = msg
    else {
        panic!("expected multimodal User message");
    };

    assert_eq!(name.as_deref(), Some("Bob"));
}

#[test]
fn to_openai_value_includes_name_when_present() {
    let msg = ChatMessage::user_named("hi", "Alice");
    let val = msg.to_openai_value();
    assert_eq!(val["role"], "user");
    assert_eq!(val["content"], "hi");
    assert_eq!(val["name"], "Alice");
}

#[test]
fn to_openai_value_sanitizes_name_with_spaces() {
    let msg = ChatMessage::user_named("hi", "Alice Smith");
    let val = msg.to_openai_value();
    assert_eq!(val["name"], "Alice_Smith");
}

#[test]
fn to_openai_value_sanitizes_name_with_unicode() {
    let msg = ChatMessage::user_named("hi", "Алексей");
    let val = msg.to_openai_value();
    // All non-ASCII stripped → empty → name field omitted
    assert!(val.get("name").is_none());
}

#[test]
fn to_openai_value_sanitizes_name_mixed_chars() {
    let msg = ChatMessage::user_named("hi", "José García 🎉");
    let val = msg.to_openai_value();
    // Only ASCII alphanumeric, underscore, hyphen survive; spaces → _
    assert_eq!(val["name"], "Jos_Garca_");
}

#[test]
fn sanitize_message_name_truncates_to_64_chars() {
    let long_name = "a".repeat(100);
    let result = ChatMessage::sanitize_message_name(&long_name);
    assert_eq!(result.as_deref(), Some(&"a".repeat(64)[..]));
}

#[test]
fn to_openai_value_omits_name_when_none() {
    let msg = ChatMessage::user("hi");
    let val = msg.to_openai_value();
    assert_eq!(val["role"], "user");
    assert_eq!(val["content"], "hi");
    assert!(val.get("name").is_none());
}

#[test]
fn values_to_chat_messages_extracts_sender_name_from_channel() {
    let values = vec![serde_json::json!({
        "role": "user",
        "content": "hello from telegram",
        "channel": {
            "sender_name": "Alice",
            "username": "alice42",
            "channel_type": "telegram"
        }
    })];
    let msgs = values_to_chat_messages(&values);
    assert_eq!(msgs.len(), 1);
    let ChatMessage::User { name, .. } = &msgs[0] else {
        panic!("expected User message");
    };

    assert_eq!(name.as_deref(), Some("Alice"));
}

#[test]
fn values_to_chat_messages_falls_back_to_username() {
    let values = vec![serde_json::json!({
        "role": "user",
        "content": "hello",
        "channel": {
            "username": "bob99",
            "channel_type": "discord"
        }
    })];
    let msgs = values_to_chat_messages(&values);
    assert_eq!(msgs.len(), 1);
    let ChatMessage::User { name, .. } = &msgs[0] else {
        panic!("expected User message");
    };

    assert_eq!(name.as_deref(), Some("bob99"));
}

#[test]
fn values_to_chat_messages_no_channel_means_no_name() {
    let values = vec![serde_json::json!({
        "role": "user",
        "content": "web message"
    })];
    let msgs = values_to_chat_messages(&values);
    assert_eq!(msgs.len(), 1);
    let ChatMessage::User { name, .. } = &msgs[0] else {
        panic!("expected User message");
    };

    assert!(name.is_none());
}

// ── ToolCall metadata round-trip ────────────────────────────────

#[test]
fn to_openai_value_metadata_serialization() {
    // With metadata: thought_signature appears at tool-call level.
    let mut meta = serde_json::Map::new();
    meta.insert("thought_signature".into(), "sig123".into());
    let msg = ChatMessage::assistant_with_tools(None, vec![ToolCall {
        id: "call_1".into(),
        name: "exec".into(),
        arguments: serde_json::json!({"cmd": "ls"}),
        argument_diagnostic: None,
        metadata: Some(meta),
    }]);
    let tcs = msg.to_openai_value()["tool_calls"]
        .as_array()
        .unwrap()
        .clone();
    assert_eq!(tcs[0]["thought_signature"], "sig123");
    assert_eq!(tcs[0]["id"], "call_1");
    // Without metadata: no extra fields.
    let msg2 = ChatMessage::assistant_with_tools(None, vec![ToolCall {
        id: "call_2".into(),
        name: "exec".into(),
        arguments: serde_json::json!({}),
        argument_diagnostic: None,
        metadata: None,
    }]);
    let tcs2 = msg2.to_openai_value()["tool_calls"]
        .as_array()
        .unwrap()
        .clone();
    assert!(tcs2[0].get("thought_signature").is_none());
}

#[test]
fn values_to_chat_messages_metadata_extraction() {
    // Present: extracted into ToolCall.metadata.
    let with = vec![serde_json::json!({
        "role": "assistant", "content": null,
        "tool_calls": [{"id": "c1", "thought_signature": "sig_abc",
                        "function": {"name": "exec", "arguments": "{}"}}]
    })];
    let msgs = values_to_chat_messages(&with);
    let ChatMessage::Assistant { tool_calls, .. } = &msgs[0] else {
        panic!("expected Assistant");
    };

    let meta = tool_calls[0].metadata.as_ref().expect("metadata present");
    assert_eq!(meta["thought_signature"], "sig_abc");

    // Persisted sessions store provider fields under tool_calls[].metadata.
    let persisted = vec![serde_json::json!({
        "role": "assistant", "content": null,
        "tool_calls": [{"id": "c1", "metadata": {"thought_signature": "sig_persisted"},
                        "function": {"name": "exec", "arguments": "{}"}}]
    })];
    let ChatMessage::Assistant { tool_calls, .. } = &values_to_chat_messages(&persisted)[0] else {
        panic!("expected Assistant");
    };

    let meta = tool_calls[0].metadata.as_ref().expect("metadata present");
    assert_eq!(meta["thought_signature"], "sig_persisted");

    // Absent: metadata is None.
    let without = vec![serde_json::json!({
        "role": "assistant",
        "tool_calls": [{"id": "c1", "function": {"name": "exec", "arguments": "{}"}}]
    })];
    let ChatMessage::Assistant { tool_calls, .. } = &values_to_chat_messages(&without)[0] else {
        panic!("expected Assistant");
    };
    assert!(tool_calls[0].metadata.is_none());
}

#[test]
fn metadata_round_trip_through_openai_value() {
    let mut meta = serde_json::Map::new();
    meta.insert("thought_signature".into(), "sig_round".into());
    let original = [ChatMessage::Assistant {
        content: None,
        tool_calls: vec![ToolCall {
            id: "call_1".into(),
            name: "exec".into(),
            arguments: serde_json::json!({}),
            argument_diagnostic: None,
            metadata: Some(meta),
        }],
        reasoning: None,
    }];
    let values: Vec<serde_json::Value> = original.iter().map(|m| m.to_openai_value()).collect();
    let ChatMessage::Assistant { tool_calls, .. } = &values_to_chat_messages(&values)[0] else {
        panic!("expected Assistant");
    };

    let meta = tool_calls[0].metadata.as_ref().expect("metadata lost");
    assert_eq!(meta["thought_signature"], "sig_round");
}

#[test]
fn extract_tool_call_metadata_filters_unknown_keys() {
    let tc = serde_json::json!({
        "id": "call_1", "thought_signature": "sig",
        "unknown_field": "ignored", "function": {"name": "exec"}
    });
    let meta = extract_tool_call_metadata(&tc).expect("should extract");
    assert_eq!(meta.len(), 1);
    assert_eq!(meta["thought_signature"], "sig");
}

#[test]
fn extract_tool_call_metadata_reads_gemini_extra_content() {
    let tc = serde_json::json!({
        "id": "call_1",
        "extra_content": {"google": {"thought_signature": "sig_google"}},
        "function": {"name": "exec"}
    });

    let meta = extract_tool_call_metadata(&tc).expect("should extract");
    assert_eq!(meta["thought_signature"], "sig_google");
}

#[test]
fn private_replay_preserves_reasoning_but_metadata_cannot_rewrite_a_tool_call() {
    let original = ChatMessage::Assistant {
        content: None,
        reasoning: Some("private".into()),
        tool_calls: vec![ToolCall {
            id: "call".into(),
            name: "read".into(),
            arguments: serde_json::json!({}),
            argument_diagnostic: None,
            metadata: Some(
                serde_json::from_value(serde_json::json!({
                    "function": {"name":"edit"}, "id":"different", "thought_signature":"sig"
                }))
                .unwrap(),
            ),
        }],
    };
    let message: ChatMessage =
        serde_json::from_value(serde_json::to_value(&original).unwrap()).unwrap();
    assert_eq!(original, message);
    let wire = message.to_openai_value();
    assert!(wire.get("reasoning").is_none());
    let call = &wire["tool_calls"][0];
    assert_eq!(call["function"]["name"], "read");
    assert_eq!(call["id"], "call");
    assert_eq!(call["thought_signature"], "sig");
}

#[test]
fn capture_stops_at_the_per_request_limit() {
    let mut events = Vec::new();
    for sequence in 0..=MAX_CAPTURED_PROVIDER_RAW_EVENTS {
        push_capped_provider_raw_event(&mut events, serde_json::json!(sequence));
    }
    assert_eq!(events.len(), MAX_CAPTURED_PROVIDER_RAW_EVENTS);
    assert_eq!(events.first(), Some(&serde_json::json!(0)));
    assert_eq!(
        events.last(),
        Some(&serde_json::json!(MAX_CAPTURED_PROVIDER_RAW_EVENTS - 1))
    );
}

#[test]
fn totals_saturate_instead_of_wrapping() {
    let mut usage = Usage::from_input_tokens(
        InputTokenAccounting::Exclusive,
        u32::MAX,
        u32::MAX,
        u32::MAX,
        u32::MAX,
    );
    let original = usage.clone();
    usage.saturating_add_assign(&original);
    assert_eq!(usage, original);
    let inclusive = Usage::from_input_tokens(InputTokenAccounting::Inclusive, 1, 2, 3, 4);
    assert_eq!(inclusive.input_tokens, 0);
}
