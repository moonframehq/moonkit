use {moonkit_llm::*, serde_json::json};

#[test]
fn tool_controls_parse_from_tool_context() {
    let context = serde_json::json!({
        "active_tools": ["classify_destination", "send_document"],
        "tool_choice": { "type": "tool", "name": "classify_destination" }
    });

    let controls = AgentToolControls::from_tool_context(Some(&context));

    assert_eq!(
        controls.active_tools,
        Some(vec![
            "classify_destination".to_string(),
            "send_document".to_string(),
        ])
    );
    assert_eq!(
        controls.tool_choice,
        Some(ToolChoice::Tool {
            name: "classify_destination".to_string(),
        })
    );
}

#[test]
fn tool_controls_parse_any_variant() {
    let context = serde_json::json!({
        "tool_choice": { "type": "any" }
    });
    let controls = AgentToolControls::from_tool_context(Some(&context));
    assert_eq!(controls.tool_choice, Some(ToolChoice::Any));
    assert!(controls.active_tools.is_none());
}

#[test]
fn tool_controls_none_context_returns_default() {
    let controls = AgentToolControls::from_tool_context(None);
    assert!(controls.is_empty());
    assert!(controls.session_key.is_none());
}

#[test]
fn tool_controls_extracts_session_key_and_skips_serialization() {
    let context = serde_json::json!({
        "_session_key": "  session:abc-123  "
    });
    let controls = AgentToolControls::from_tool_context(Some(&context));
    assert_eq!(controls.session_key.as_deref(), Some("session:abc-123"));
    assert!(controls.is_empty());

    let serialized = serde_json::to_string(&controls).unwrap_or_default();
    assert!(!serialized.contains("session_key"));
    assert!(!serialized.contains("session:abc-123"));
}

#[test]
fn tool_controls_preserves_operator_empty_active_tools_and_ignores_null_tool_choice() {
    let context = serde_json::json!({
        "active_tools": [],
        "tool_choice": null,
    });
    let controls = AgentToolControls::from_tool_context(Some(&context));
    assert_eq!(controls.active_tools, Some(Vec::new()));
    assert!(controls.tool_choice.is_none());
    assert!(!controls.is_empty());

    let null_both = serde_json::json!({
        "active_tools": null,
        "tool_choice": null,
    });
    let null_controls = AgentToolControls::from_tool_context(Some(&null_both));
    assert!(null_controls.active_tools.is_none());
    assert!(null_controls.tool_choice.is_none());
    assert!(null_controls.is_empty());
}

#[test]
fn preset_preserves_fallback_order_and_reasoning_alias() {
    let value = json!({
        "model":"primary::chat",
        "fallback_models":["second::chat", "third::org/chat"],
        "reasoning_effort":"extra-high",
        "tool_controls":{"active_tools":["read"],"tool_choice":{"type":"tool","name":"edit"}}
    });
    let settings: AgentModelConfig = serde_json::from_value(value).unwrap();
    assert_eq!(settings.model.as_deref(), Some("primary::chat"));
    assert_eq!(settings.fallback_models, [
        "second::chat",
        "third::org/chat"
    ]);
    assert_eq!(settings.reasoning_effort, Some(ReasoningEffort::ExtraHigh));
    assert_eq!(
        serde_json::to_value(&settings).unwrap()["reasoning_effort"],
        "xhigh"
    );
    assert!(
        matches!(settings.tool_controls.validate(), Err(Error::InactiveTool {name}) if name=="edit")
    );
}

#[test]
fn every_effort_round_trips_across_text_and_settings() {
    for &level in ReasoningEffort::ALL {
        assert_eq!(ReasoningEffort::try_from(level.as_str()).unwrap(), level);
        assert_eq!(serde_json::to_value(level).unwrap(), level.as_str());
        assert_eq!(
            serde_json::from_value::<ReasoningEffort>(json!(level.as_str())).unwrap(),
            level
        );
    }
    assert!(matches!(
        ReasoningEffort::try_from("unknown"),
        Err(Error::UnknownReasoningEffort(_))
    ));
}

#[test]
fn legacy_credentials_are_import_only_and_urls_are_redacted_in_debug() {
    let settings: ProvidersConfig = serde_json::from_value(json!({
        "offered":["local-llm","custom"],
        "local":{"enabled":false},
        "custom":{"url":"https://example.invalid/v1","api_key":"fixture-only","models":["chat"]}
    }))
    .unwrap();
    let custom = settings.get("custom").unwrap();
    assert!(custom.api_key.is_some());
    assert_eq!(
        custom.base_url.as_deref(),
        Some("https://example.invalid/v1")
    );
    assert!(!settings.is_enabled("local-llm"));
    assert!(!settings.is_enabled("openai"));
    assert!(settings.is_enabled("custom"));
    assert!(custom.fetch_models);
    assert_eq!(custom.stream_transport, ProviderStreamTransport::Sse);
    assert_eq!(custom.cache_retention, CacheRetention::Short);
    assert_eq!(custom.tool_mode, ToolMode::Auto);
    assert_eq!(custom.wire_api, WireApi::ChatCompletions);
    assert!(!format!("{settings:?}").contains("fixture-only"));
    assert!(!format!("{settings:?}").contains("example.invalid"));
    let saved = serde_json::to_value(settings).unwrap();
    assert!(!saved.to_string().contains("fixture-only"));
    assert!(saved["custom"].get("api_key").is_none());
    assert_eq!(saved["custom"]["base_url"], "https://example.invalid/v1");
}

#[test]
fn provider_overrides_round_trip_and_zero_windows_are_rejected() {
    let value = json!({"stream_transport":"websocket","wire_api":"responses","tool_mode":"text","cache_retention":"long","fetch_models":false,"model_overrides":{"org/model":{"context_window":12345}}});
    let entry: ProviderEntry = serde_json::from_value(value.clone()).unwrap();
    assert_eq!(
        entry.model_overrides["org/model"].context_window,
        Some(12345)
    );
    let saved = serde_json::to_value(entry).unwrap();
    for (name, field) in value.as_object().unwrap() {
        assert_eq!(&saved[name], field);
    }
    assert!(serde_json::from_value::<ModelOverride>(json!({"context_window":0})).is_err());
}

#[test]
fn chat_defaults_and_legacy_settings_are_preserved() {
    let config: ChatConfig = serde_json::from_value(json!({})).unwrap();
    assert_eq!(config, ChatConfig::default());
    let config: ChatConfig = serde_json::from_value(json!({
       "reasoning_default":"max","prompt_memory_mode":"frozen-at-session-start",
       "allowed_models":["legacy"],"compaction":{"mode":"recency_preserving"}
    }))
    .unwrap();
    assert_eq!(config.reasoning_default, Some(ReasoningEffort::Max));
    assert_eq!(config.allowed_models, ["legacy"]);
    assert_eq!(
        config.prompt_memory_mode,
        PromptMemoryMode::FrozenAtSessionStart
    );
    assert_eq!(config.compaction.mode, CompactionMode::RecencyPreserving);
    assert_eq!(
        config,
        serde_json::from_value(serde_json::to_value(&config).unwrap()).unwrap()
    );
}
