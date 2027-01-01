#[test]
fn parse_model_entry_reads_context_window_metadata() {
    let entry = serde_json::json!({
        "id": "claude-opus-4.8",
        "name": "Claude Opus 4.8",
        "context_window": 1_000_000,
    });

    let Some(model) = crate::http::copilot::parse_model_entry(&entry) else {
        panic!("model entry should parse");
    };
    let Some(capabilities) = model.capabilities else {
        panic!("capabilities should be populated");
    };
    assert_eq!(capabilities.context_window, 1_000_000);
}

#[test]
fn parse_model_entry_reads_nested_context_window_metadata() {
    let entry = serde_json::json!({
        "id": "claude-opus-4.8",
        "name": "Claude Opus 4.8",
        "capabilities": {
            "limits": {
                "maxInputTokens": 1_000_000,
            },
        },
    });

    let Some(model) = crate::http::copilot::parse_model_entry(&entry) else {
        panic!("model entry should parse");
    };
    let Some(capabilities) = model.capabilities else {
        panic!("capabilities should be populated");
    };
    assert_eq!(capabilities.context_window, 1_000_000);
}

#[test]
fn parse_model_entry_keeps_fast_mode_at_standard_claude_window() {
    let entry = serde_json::json!({
        "id": "claude-opus-4.8-fast",
        "name": "Claude Opus 4.8 (fast mode)",
        "context_window": 1_000_000,
    });

    let Some(model) = crate::http::copilot::parse_model_entry(&entry) else {
        panic!("model entry should parse");
    };
    let Some(capabilities) = model.capabilities else {
        panic!("capabilities should be populated");
    };
    assert_eq!(capabilities.context_window, 200_000);
}
