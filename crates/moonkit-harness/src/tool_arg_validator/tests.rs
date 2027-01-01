use {
    crate::tool_arg_validator::*,
    moonkit_llm::{ToolCallArgumentDiagnostic, ToolCallArgumentSource},
    serde_json::json,
};

#[test]
fn empty_schema_always_passes() {
    assert!(validate_tool_args(&json!({}), &json!({})).is_ok());
    assert!(validate_tool_args(&json!({}), &json!({"x": 1})).is_ok());
}

#[test]
fn schema_without_required_passes_on_empty_args() {
    let schema = json!({
        "type": "object",
        "properties": { "command": { "type": "string" } }
    });
    assert!(validate_tool_args(&schema, &json!({})).is_ok());
}

#[test]
fn missing_required_field_is_reported() {
    let schema = json!({
        "type": "object",
        "properties": { "command": { "type": "string" } },
        "required": ["command"]
    });
    let err = validate_tool_args(&schema, &json!({})).unwrap_err();
    assert_eq!(err.missing_required, vec!["command".to_string()]);
    assert!(err.type_mismatches.is_empty());
}

#[test]
fn validation_error_can_include_argument_decode_diagnostic() {
    let schema = json!({
        "type": "object",
        "properties": { "command": { "type": "string" } },
        "required": ["command"]
    });
    let err = validate_tool_args(&schema, &json!({})).unwrap_err();
    let diagnostic = ToolCallArgumentDiagnostic {
        source: ToolCallArgumentSource::EmptyString,
        raw_len: Some(0),
        raw_preview: Some(String::new()),
        parse_error: None,
    };

    assert_eq!(
        err.short_summary_with_argument_diagnostic(Some(&diagnostic)),
        "missing=command arg_decode=empty-string raw_len=0"
    );
    let message = err.to_llm_error_message_with_argument_diagnostic("exec", Some(&diagnostic));
    assert!(message.contains("Argument decode status: arg_decode=empty-string raw_len=0."));
    assert!(!message.contains("Raw argument preview:"));
}

#[test]
fn required_null_must_match_the_declared_type() {
    let schema = json!({
        "type": "object",
        "properties": { "command": { "type": "string" } },
        "required": ["command"]
    });
    let err = validate_tool_args(&schema, &json!({"command": null})).unwrap_err();
    assert!(err.missing_required.is_empty());
    assert_eq!(err.type_mismatches[0].actual, "null");
    for kind in [json!("null"), json!(["integer", "null"])] {
        let schema = json!({"properties":{"value":{"type":kind}}, "required":["value"]});
        assert!(validate_tool_args(&schema, &json!({"value":null})).is_ok());
        assert!(validate_tool_args(&schema, &json!({})).is_err());
        assert!(validate_tool_args(&schema, &json!({"value":"bad"})).is_err());
    }
}

#[test]
fn wrong_type_is_reported() {
    let schema = json!({
        "type": "object",
        "properties": { "command": { "type": "string" } },
        "required": ["command"]
    });
    let err = validate_tool_args(&schema, &json!({"command": 42})).unwrap_err();
    assert!(err.missing_required.is_empty());
    assert_eq!(err.type_mismatches.len(), 1);
    assert_eq!(err.type_mismatches[0].field, "command");
    assert_eq!(err.type_mismatches[0].expected, "string");
    assert_eq!(err.type_mismatches[0].actual, "number");
}

#[test]
fn multiple_required_missing() {
    let schema = json!({
        "type": "object",
        "properties": {
            "a": { "type": "string" },
            "b": { "type": "string" }
        },
        "required": ["a", "b"]
    });
    let err = validate_tool_args(&schema, &json!({})).unwrap_err();
    assert_eq!(err.missing_required.len(), 2);
}

#[test]
fn valid_args_pass() {
    let schema = json!({
        "type": "object",
        "properties": {
            "command": { "type": "string" },
            "cwd": { "type": "string" }
        },
        "required": ["command"]
    });
    assert!(validate_tool_args(&schema, &json!({"command": "ls", "cwd": "/tmp"})).is_ok());
}

#[test]
fn optional_field_wrong_type_still_reports() {
    let schema = json!({
        "type": "object",
        "properties": {
            "command": { "type": "string" },
            "timeout": { "type": "integer" }
        },
        "required": ["command"]
    });
    let err =
        validate_tool_args(&schema, &json!({"command": "ls", "timeout": "slow"})).unwrap_err();
    assert!(err.missing_required.is_empty());
    assert_eq!(err.type_mismatches.len(), 1);
    assert_eq!(err.type_mismatches[0].field, "timeout");
}

#[test]
fn non_object_args_with_required_fails() {
    let schema = json!({
        "type": "object",
        "properties": { "command": { "type": "string" } },
        "required": ["command"]
    });
    let err = validate_tool_args(&schema, &json!("ls")).unwrap_err();
    assert_eq!(err.missing_required, vec!["command".to_string()]);
}

#[test]
fn unknown_type_is_permissive() {
    let schema = json!({
        "type": "object",
        "properties": { "x": { "type": "some_future_thing" } },
        "required": ["x"]
    });
    assert!(validate_tool_args(&schema, &json!({"x": "anything"})).is_ok());
}

#[test]
fn array_and_object_types() {
    let schema = json!({
        "type": "object",
        "properties": {
            "items": { "type": "array" },
            "meta":  { "type": "object" }
        },
        "required": ["items", "meta"]
    });
    assert!(validate_tool_args(&schema, &json!({"items": [1,2], "meta": {"k": "v"}})).is_ok());
    let err =
        validate_tool_args(&schema, &json!({"items": "not-an-array", "meta": {}})).unwrap_err();
    assert_eq!(err.type_mismatches.len(), 1);
    assert_eq!(err.type_mismatches[0].field, "items");
}

#[test]
fn llm_error_message_is_directive() {
    let schema = json!({
        "type": "object",
        "properties": { "command": { "type": "string" } },
        "required": ["command"]
    });
    let err = validate_tool_args(&schema, &json!({})).unwrap_err();
    let msg = err.to_llm_error_message("exec");
    assert!(msg.contains("exec"));
    assert!(msg.contains("command"));
    assert!(msg.contains("Do not retry"));
    assert!(msg.contains("respond in plain text"));
}

#[test]
fn integer_accepts_integer_valued_floats() {
    // Some LLMs (e.g. via OpenAI JSON-mode) emit integers with a trailing
    // decimal point. Schema says "integer" — we must not reject 30.0.
    let schema = json!({
        "type": "object",
        "properties": { "timeout": { "type": "integer" } },
        "required": ["timeout"]
    });
    assert!(validate_tool_args(&schema, &json!({"timeout": 30})).is_ok());
    assert!(validate_tool_args(&schema, &json!({"timeout": 30.0})).is_ok());
    // A non-integer float must still be rejected.
    let err = validate_tool_args(&schema, &json!({"timeout": 30.5})).unwrap_err();
    assert_eq!(err.type_mismatches.len(), 1);
    assert_eq!(err.type_mismatches[0].field, "timeout");
}

#[test]
fn union_type_array_accepts_any_matching_type() {
    let schema = json!({
        "type": "object",
        "properties": {
            "schedule": { "type": ["object", "string", "integer"] },
            "maybe_null": { "type": ["string", "null"] }
        },
        "required": ["schedule"]
    });

    assert!(
        validate_tool_args(
            &schema,
            &json!({"schedule": {"kind": "at"}, "maybe_null": "ok"})
        )
        .is_ok()
    );
    assert!(
        validate_tool_args(
            &schema,
            &json!({"schedule": "0 9 * * *", "maybe_null": null})
        )
        .is_ok()
    );
    assert!(
        validate_tool_args(
            &schema,
            &json!({"schedule": 1_700_000_000_000u64, "maybe_null": "ok"})
        )
        .is_ok()
    );
}

#[test]
fn union_type_array_reports_mismatch_when_nothing_matches() {
    let schema = json!({
        "type": "object",
        "properties": {
            "schedule": { "type": ["object", "string", "integer"] }
        },
        "required": ["schedule"]
    });

    let err = validate_tool_args(&schema, &json!({"schedule": false})).unwrap_err();
    assert_eq!(err.type_mismatches.len(), 1);
    assert_eq!(err.type_mismatches[0].expected, "object | string | integer");
    assert_eq!(err.type_mismatches[0].actual, "boolean");
}

#[test]
fn short_summary_captures_both_kinds() {
    let schema = json!({
        "type": "object",
        "properties": {
            "a": { "type": "string" },
            "b": { "type": "integer" }
        },
        "required": ["a", "b"]
    });
    let err = validate_tool_args(&schema, &json!({"b": "wrong"})).unwrap_err();
    let s = err.short_summary();
    assert!(s.contains("missing=a"));
    assert!(s.contains("type_mismatch=b:integer!=string"));
}

/// The browser-tool failure class that motivated this change: a small model
/// sends `full_page` as the string `"true"` and an integer field as a
/// numeric string. After coercion the call validates cleanly.
#[test]
fn coerces_browser_style_stringified_scalars() {
    let schema = json!({
        "type": "object",
        "properties": {
            "full_page": { "type": "boolean" },
            "timeout_ms": { "type": "integer" },
            "url": { "type": "string" }
        }
    });
    let mut args = json!({
        "full_page": "true",
        "timeout_ms": "5000",
        "url": "https://example.com"
    });
    // Pre-coercion these would be rejected by the validator.
    assert!(validate_tool_args(&schema, &args).is_err());

    coerce_scalar_args(&schema, &mut args);

    assert_eq!(args["full_page"], json!(true));
    assert_eq!(args["timeout_ms"], json!(5000));
    // Genuine strings are untouched.
    assert_eq!(args["url"], json!("https://example.com"));
    assert!(validate_tool_args(&schema, &args).is_ok());
}

#[test]
fn coerces_false_and_negative_and_float() {
    let schema = json!({
        "type": "object",
        "properties": {
            "flag": { "type": "boolean" },
            "offset": { "type": "integer" },
            "ratio": { "type": "number" }
        }
    });
    let mut args = json!({"flag": "False", "offset": "-12", "ratio": "0.5"});
    coerce_scalar_args(&schema, &mut args);
    assert_eq!(args["flag"], json!(false));
    assert_eq!(args["offset"], json!(-12));
    assert_eq!(args["ratio"], json!(0.5));
}

/// When a field's schema also permits `string`, the model may have meant a
/// string — never coerce it.
#[test]
fn leaves_string_union_fields_alone() {
    let schema = json!({
        "type": "object",
        "properties": {
            "schedule": { "type": ["integer", "string"] }
        }
    });
    let mut args = json!({"schedule": "5"});
    coerce_scalar_args(&schema, &mut args);
    assert_eq!(
        args["schedule"],
        json!("5"),
        "string-typed union must stay a string"
    );
}

/// Unparseable strings are left for the validator to reject, not mangled.
#[test]
fn leaves_unparseable_strings_for_the_validator() {
    let schema = json!({
        "type": "object",
        "properties": {
            "count": { "type": "integer" },
            "flag": { "type": "boolean" }
        }
    });
    let mut args = json!({"count": "not-a-number", "flag": "maybe"});
    coerce_scalar_args(&schema, &mut args);
    assert_eq!(args["count"], json!("not-a-number"));
    assert_eq!(args["flag"], json!("maybe"));
    assert!(validate_tool_args(&schema, &args).is_err());
}

/// A nullable union (`["integer", "null"]`) with no `string` still coerces.
#[test]
fn coerces_into_nullable_numeric_union() {
    let schema = json!({
        "type": "object",
        "properties": { "ref_": { "type": ["integer", "null"] } }
    });
    let mut args = json!({"ref_": "14"});
    coerce_scalar_args(&schema, &mut args);
    assert_eq!(args["ref_"], json!(14));
}

/// Non-object args and schemas without `properties` are no-ops.
#[test]
fn coercion_is_a_noop_for_unstructured_inputs() {
    let mut scalar = json!("plain");
    coerce_scalar_args(
        &json!({"properties": {"x": {"type": "integer"}}}),
        &mut scalar,
    );
    assert_eq!(scalar, json!("plain"));

    let mut args = json!({"x": "5"});
    coerce_scalar_args(&json!({}), &mut args);
    assert_eq!(
        args["x"],
        json!("5"),
        "no properties → nothing to coerce toward"
    );
}
