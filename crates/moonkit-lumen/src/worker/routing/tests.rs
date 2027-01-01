use {
    super::*,
    crate::protocol::ModelStatus,
    moonkit_llm::{ToolCall, ToolCallArgumentDiagnostic, ToolCallArgumentSource},
};

#[test]
fn renewed_grants_explain_why_identical_labels_require_consent() {
    let old = Destination {
        choice: "first".into(),
        provider: "provider".into(),
        grant: None,
        kind: "custom".into(),
        alias: "Work".into(),
        endpoint: "https://example.org/v1".into(),
        model: "chat".into(),
    };
    let mut new = old.clone();
    new.choice = "second".into();
    assert_eq!(old.label(), new.label());
    assert!(new.transfer_question(Some(&old)).contains("account"));
    new.choice.clone_from(&old.choice);
    new.grant = Some(providers::Grant::Key(uuid::Uuid::nil()));
    assert_ne!(old, new);
    assert!(new.transfer_question(Some(&old)).contains("account"));
    new.model = "vision".into();
    assert!(new.transfer_question(Some(&old)).contains("new model"));
}

#[test]
fn local_choices_never_route_to_or_from_network_accounts() {
    use crate::protocol::{Provider, Tuning};
    let provider = |kind: &str, target: &str| Provider {
        kind: kind.into(),
        ready: true,
        enabled: true,
        models: vec![Model {
            enabled: true,
            choice: kind.into(),
            status: ModelStatus::Untested,
            tuning: Tuning {
                fallbacks: vec![target.into()],
                ..Default::default()
            },
            ..Default::default()
        }],
        ..Default::default()
    };
    let mut settings = Snapshot {
        supports_routing: true,
        providers: vec![
            provider("local-llm", "custom"),
            provider("custom", "local-llm"),
        ],
        ..Default::default()
    };
    assert!(route(&settings, Some("local-llm")).is_none());
    assert!(route(&settings, Some("custom")).is_none());
    settings.providers[0].models[0].tuning.fallbacks.clear();
    assert!(route(&settings, Some("local-llm")).is_some());
}

#[test]
fn only_public_tool_data_crosses_the_destination_boundary() -> anyhow::Result<()> {
    let mut messages = vec![
        ChatMessage::Assistant {
            content: Some("public answer".into()),
            reasoning: Some("private thought".into()),
            tool_calls: vec![ToolCall {
                id: "private id".into(),
                name: "read_file".into(),
                arguments: json!({"path":"note"}),
                metadata: Some(serde_json::Map::from_iter([(
                    "thought_signature".into(),
                    json!("private signature"),
                )])),
                argument_diagnostic: Some(ToolCallArgumentDiagnostic {
                    source: ToolCallArgumentSource::RepairedString,
                    raw_len: Some(7),
                    raw_preview: Some("private preview".into()),
                    parse_error: None,
                }),
            }],
        },
        ChatMessage::tool("private id", "public result"),
    ];
    portable(&mut messages);
    let serialized = serde_json::to_string(&messages)?;
    assert!(!serialized.contains("private"));
    assert!(serialized.contains("public result") && serialized.contains("public answer"));
    let [
        ChatMessage::Assistant { tool_calls, .. },
        ChatMessage::Tool { tool_call_id, .. },
    ] = messages.as_slice()
    else {
        anyhow::bail!("The portable history lost the tool pairing");
    };
    assert_eq!(tool_calls[0].id, *tool_call_id);
    Ok(())
}

#[test]
fn only_typed_host_blocks_can_select_a_recovery_message() {
    let blocked = Error::from(Block::Uncertain);
    assert!(!blocked.allows_fallback());
    assert_eq!(failure(blocked).message, super::super::effects::UNCERTAIN);
    let spoof = Error::Blocked(super::super::effects::UNCERTAIN.into());
    assert_eq!(failure(spoof).message, CHANGED);
}

#[test]
fn text_only_fallback_omits_historical_images_without_touching_the_current_prompt() {
    use moonkit_llm::ContentPart;
    let original = ChatMessage::user_multimodal(vec![
        ContentPart::Text("before".into()),
        ContentPart::Image {
            media_type: "image/png".into(),
            data: "eA==".into(),
        },
        ContentPart::Text("after".into()),
    ]);
    let history = [text_history(&original)];
    assert_eq!(
        history[0],
        ChatMessage::user("before\n[Earlier image omitted for this text-only model]\nafter")
    );
    assert_ne!(history[0], original);
}

#[test]
fn outer_deadline_marks_the_turn_interrupted() {
    assert_eq!(
        failure(Error::Timeout).data,
        Some(json!({"sheprd_moltis_interrupted":true}))
    );
}
