mod schema_normalization;

use super::{
    normalize_tool_call_arguments_from_schemas, parse_openai_compat_usage,
    parse_responses_completion, parse_tool_calls, to_responses_api_tools,
};

#[test]
fn openai_usage_removes_cached_tokens_from_flat_input_bucket() {
    let usage = parse_openai_compat_usage(&serde_json::json!({
        "prompt_tokens": 1_000,
        "completion_tokens": 50,
        "prompt_tokens_details": {"cached_tokens": 800}
    }));

    assert_eq!(usage.input_tokens, 200);
    assert_eq!(usage.cache_read_tokens, 800);
    assert_eq!(usage.output_tokens, 50);
}

#[test]
fn responses_usage_removes_cached_tokens_from_flat_input_bucket() {
    let usage = parse_openai_compat_usage(&serde_json::json!({
        "input_tokens": 1_000,
        "output_tokens": 50,
        "input_tokens_details": {"cached_tokens": 800}
    }));

    assert_eq!(usage.input_tokens, 200);
    assert_eq!(usage.cache_read_tokens, 800);
}

#[test]
fn anthropic_compatible_usage_keeps_exclusive_input_bucket() {
    let usage = parse_openai_compat_usage(&serde_json::json!({
        "input_tokens": 200,
        "output_tokens": 50,
        "cache_read_input_tokens": 800,
        "cache_creation_input_tokens": 20
    }));

    assert_eq!(usage.input_tokens, 200);
    assert_eq!(usage.cache_read_tokens, 800);
    assert_eq!(usage.cache_write_tokens, 20);
}

/// Recursively assert that every `required` entry has a corresponding key in
/// `properties`. Panics with `path` context on the first orphaned entry.
fn assert_no_orphaned_required(schema: &serde_json::Value, path: &str) {
    let Some(obj) = schema.as_object() else {
        return;
    };

    // Only check entries that are verifiably absent from the properties map.
    // `required` without `properties` is valid JSON Schema (e.g. with
    // `additionalProperties` or `patternProperties`), so skip the check
    // when no `properties` map exists.
    if let (Some(required), Some(props)) = (
        obj.get("required").and_then(|v| v.as_array()),
        obj.get("properties").and_then(|v| v.as_object()),
    ) {
        for entry in required {
            if let Some(name) = entry.as_str() {
                assert!(
                    props.contains_key(name),
                    "orphaned required entry \"{name}\" at {path} — not in properties {:?}",
                    props.keys().collect::<Vec<_>>()
                );
            }
        }
    }

    // Recurse into properties
    if let Some(props) = obj.get("properties").and_then(|v| v.as_object()) {
        for (key, value) in props {
            assert_no_orphaned_required(value, &format!("{path}.properties.{key}"));
        }
    }
    // Recurse into items
    if let Some(items) = obj.get("items") {
        if items.is_object() {
            assert_no_orphaned_required(items, &format!("{path}.items"));
        } else if let Some(arr) = items.as_array() {
            for (i, item) in arr.iter().enumerate() {
                assert_no_orphaned_required(item, &format!("{path}.items[{i}]"));
            }
        }
    }
    // Recurse into anyOf/oneOf/allOf
    for keyword in ["anyOf", "oneOf", "allOf"] {
        if let Some(variants) = obj.get(keyword).and_then(|v| v.as_array()) {
            for (i, variant) in variants.iter().enumerate() {
                assert_no_orphaned_required(variant, &format!("{path}.{keyword}[{i}]"));
            }
        }
    }
    // Recurse into additionalProperties
    if let Some(ap) = obj.get("additionalProperties")
        && ap.is_object()
    {
        assert_no_orphaned_required(ap, &format!("{path}.additionalProperties"));
    }
}

#[test]
fn parse_tool_calls_preserves_native_falsy_types() {
    let msg = serde_json::json!({
        "tool_calls": [{
            "id": "call_1",
            "function": {
                "name": "grep",
                "arguments": {
                    "offset": 0,
                    "multiline": false,
                    "type": null
                }
            }
        }]
    });

    let calls = parse_tool_calls(&msg);

    assert_eq!(calls.len(), 1);
    assert_eq!(calls[0].arguments["offset"], 0);
    assert_eq!(calls[0].arguments["multiline"], false);
    assert!(calls[0].arguments["type"].is_null());
}

#[test]
fn parse_tool_calls_preserve_issue_693_examples() {
    let msg = serde_json::json!({
        "tool_calls": [
            {
                "id": "call_exec",
                "function": {
                    "name": "exec",
                    "arguments": {
                        "command": "echo hello",
                        "timeout": 0
                    }
                }
            },
            {
                "id": "call_edit",
                "function": {
                    "name": "Edit",
                    "arguments": {
                        "replace_all": false
                    }
                }
            },
            {
                "id": "call_grep",
                "function": {
                    "name": "Grep",
                    "arguments": {
                        "offset": 0,
                        "multiline": false,
                        "type": null
                    }
                }
            }
        ]
    });

    let calls = parse_tool_calls(&msg);

    assert_eq!(calls.len(), 3);
    assert_eq!(calls[0].arguments["timeout"], 0);
    assert_eq!(calls[1].arguments["replace_all"], false);
    assert_eq!(calls[2].arguments["offset"], 0);
    assert_eq!(calls[2].arguments["multiline"], false);
    assert!(calls[2].arguments["type"].is_null());
}

#[test]
fn normalize_nullable_enum_none_sentinel_to_null() {
    let tools = vec![serde_json::json!({
        "name": "mcp_tavily_search",
        "description": "Search",
        "parameters": {
            "type": "object",
            "properties": {
                "query": { "type": "string" },
                "time_range": {
                    "type": "string",
                    "enum": ["day", "week", "month", "year"]
                },
                "country": {
                    "type": "string",
                    "enum": ["US", "UK", "FR", "DE"]
                }
            },
            "required": ["query"]
        }
    })];
    let mut tool_calls = vec![moonkit_llm::ToolCall {
        id: "call_1".to_string(),
        name: "mcp_tavily_search".to_string(),
        arguments: serde_json::json!({
            "query": "rust async",
            "time_range": "None",
            "country": "None"
        }),
        argument_diagnostic: None,
        metadata: None,
    }];

    normalize_tool_call_arguments_from_schemas(&mut tool_calls, &tools);

    assert_eq!(tool_calls[0].arguments["query"], "rust async");
    assert!(tool_calls[0].arguments["time_range"].is_null());
    assert!(tool_calls[0].arguments["country"].is_null());
}

#[test]
fn normalize_preserves_literal_none_enum_value() {
    let tools = vec![serde_json::json!({
        "name": "set_mode",
        "parameters": {
            "type": "object",
            "properties": {
                "mode": { "type": "string", "enum": ["None", "fast"] }
            }
        }
    })];
    let mut tool_calls = vec![moonkit_llm::ToolCall {
        id: "call_1".to_string(),
        name: "set_mode".to_string(),
        arguments: serde_json::json!({ "mode": "None" }),
        argument_diagnostic: None,
        metadata: None,
    }];

    normalize_tool_call_arguments_from_schemas(&mut tool_calls, &tools);

    assert_eq!(tool_calls[0].arguments["mode"], "None");
}

#[test]
fn normalize_null_only_empty_string_to_null() {
    let tools = vec![serde_json::json!({
        "name": "serialization_probe",
        "parameters": {
            "type": "object",
            "properties": {
                "kind": { "type": "null" },
                "label": { "type": "string" }
            },
            "required": ["kind", "label"]
        }
    })];
    let mut tool_calls = vec![moonkit_llm::ToolCall {
        id: "call_1".to_string(),
        name: "serialization_probe".to_string(),
        arguments: serde_json::json!({ "kind": "", "label": "" }),
        argument_diagnostic: None,
        metadata: None,
    }];

    normalize_tool_call_arguments_from_schemas(&mut tool_calls, &tools);

    assert!(tool_calls[0].arguments["kind"].is_null());
    assert_eq!(tool_calls[0].arguments["label"], "");
}

#[test]
fn normalize_array_schema_decodes_json_string_array() {
    let tools = vec![serde_json::json!({
        "name": "spawn_agent",
        "parameters": {
            "type": "object",
            "properties": {
                "task": { "type": "string" },
                "allow_tools": {
                    "type": "array",
                    "items": { "type": "string" }
                }
            },
            "required": ["task"]
        }
    })];
    let mut tool_calls = vec![moonkit_llm::ToolCall {
        id: "call_1".to_string(),
        name: "spawn_agent".to_string(),
        arguments: serde_json::json!({
            "task": "list files",
            "allow_tools": "[\"list_directory\",\"read_file\"]"
        }),
        argument_diagnostic: None,
        metadata: None,
    }];

    normalize_tool_call_arguments_from_schemas(&mut tool_calls, &tools);

    assert_eq!(
        tool_calls[0].arguments["allow_tools"],
        serde_json::json!(["list_directory", "read_file"])
    );
}

#[test]
fn parse_responses_completion_preserves_native_falsy_types() {
    let resp = serde_json::json!({
        "output": [{
            "type": "function_call",
            "call_id": "call_abc",
            "name": "grep",
            "arguments": {
                "offset": 0,
                "multiline": false,
                "type": null
            }
        }],
        "usage": {"input_tokens": 20, "output_tokens": 10}
    });

    let result = parse_responses_completion(&resp);

    assert_eq!(result.tool_calls.len(), 1);
    assert_eq!(result.tool_calls[0].arguments["offset"], 0);
    assert_eq!(result.tool_calls[0].arguments["multiline"], false);
    assert!(result.tool_calls[0].arguments["type"].is_null());
}

mod schemas;
#[test]
fn derive_prompt_cache_key_is_stable_bounded_and_hides_raw_session_key() {
    use super::derive_prompt_cache_key;

    assert!(derive_prompt_cache_key("").is_none());
    assert!(derive_prompt_cache_key("   \t\n  ").is_none());

    let Some(k1) = derive_prompt_cache_key("telegram:bot1:dm:+15551234567") else {
        panic!("expected key for non-empty session");
    };
    let Some(k2) = derive_prompt_cache_key("  telegram:bot1:dm:+15551234567  ") else {
        panic!("expected key for trimmed session");
    };
    let Some(other) = derive_prompt_cache_key("telegram:bot1:dm:+15559876543") else {
        panic!("expected key for second session");
    };

    assert_eq!(k1, k2, "prompt_cache_key must be stable across calls");
    assert_ne!(k1, other, "distinct sessions must produce distinct keys");
    assert_eq!(
        k1.len(),
        64,
        "SHA-256 hex digest fits OpenAI's 64-char limit"
    );
    assert!(k1.bytes().all(|b| b.is_ascii_hexdigit()));
    assert!(!k1.contains("5551234567"));

    let very_long = "session:".to_string() + &"a".repeat(500);
    let Some(long_key) = derive_prompt_cache_key(&very_long) else {
        panic!("expected key for long session");
    };
    assert_eq!(long_key.len(), 64);
}

#[test]
fn to_responses_api_tools_sorts_deterministically_by_name() {
    let tool_z = serde_json::json!({
        "name": "zeta_tool",
        "description": "Zeta",
        "parameters": { "type": "object", "properties": { "b": { "type": "string" }, "a": { "type": "string" } } }
    });
    let tool_a = serde_json::json!({
        "name": "alpha_tool",
        "description": "Alpha",
        "parameters": { "type": "object", "properties": {} }
    });
    let tool_m = serde_json::json!({
        "name": "middle_tool",
        "description": "Middle",
        "parameters": { "type": "object", "properties": {} }
    });

    let first = to_responses_api_tools(&[tool_z.clone(), tool_a.clone(), tool_m.clone()], true);
    let second = to_responses_api_tools(&[tool_m, tool_z, tool_a], true);

    let first_json = serde_json::to_string(&first).unwrap_or_default();
    let second_json = serde_json::to_string(&second).unwrap_or_default();
    assert_eq!(
        first_json, second_json,
        "tool serialization must be byte-identical regardless of input order"
    );
    let names: Vec<&str> = first.iter().filter_map(|t| t["name"].as_str()).collect();
    assert_eq!(names, vec!["alpha_tool", "middle_tool", "zeta_tool"]);
}

#[test]
fn split_responses_instructions_for_gpt6_2_uses_leading_developer_message() {
    use {super::split_responses_instructions_and_input_for_model, moonkit_llm::ChatMessage};

    let messages = vec![
        ChatMessage::system("System part 1"),
        ChatMessage::system("System part 2"),
        ChatMessage::user("Hello"),
    ];

    let (instructions, input) =
        split_responses_instructions_and_input_for_model("gpt-6.2-sol", messages.clone());
    assert!(instructions.is_none());
    assert_eq!(input.len(), 2);
    assert_eq!(input[0]["role"], "developer");
    assert_eq!(input[0]["content"][0]["type"], "input_text");
    assert_eq!(
        input[0]["content"][0]["text"],
        "System part 1\n\nSystem part 2"
    );
    assert_eq!(input[1]["role"], "user");

    let (legacy_instructions, legacy_input) =
        split_responses_instructions_and_input_for_model("gpt-5.6-sol", messages);
    assert_eq!(
        legacy_instructions.as_deref(),
        Some("System part 1\n\nSystem part 2")
    );
    assert_eq!(legacy_input.len(), 1);
    assert_eq!(legacy_input[0]["role"], "user");
}

#[test]
fn cache_snapshots_use_the_aggregate_or_sum_ttl_buckets_exactly_once() {
    let mut snapshot = super::UsageSnapshot::default();
    snapshot.update(&serde_json::json!({"usage":{"input_tokens":9,"cache_creation":{"ephemeral_5m_input_tokens":1}}}));
    snapshot.update(&serde_json::json!({"usage":{"output_tokens":3,"cache_creation":{"ephemeral_1h_input_tokens":2}}}));
    assert_eq!(snapshot.finish().cache_write_tokens, 3);
    snapshot.update(&serde_json::json!({"usage":{"cache_creation_input_tokens":4}}));
    let usage = snapshot.finish();
    assert_eq!(usage.cache_write_tokens, 4);
    assert_eq!(usage.input_tokens, 9);
    assert_eq!(usage.output_tokens, 3);
    let responses = parse_openai_compat_usage(
        &serde_json::json!({"input_tokens":8,"input_tokens_details":{"cache_write_tokens":2}}),
    );
    assert_eq!(responses.cache_write_tokens, 2);
    assert_eq!(responses.input_tokens, 6);
}
