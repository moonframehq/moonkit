use {
    super::*,
    crate::protocol::{Model, ModelStatus, Provider},
};

#[test]
fn mixed_prompt_preserves_block_order_and_rejects_unknown_media() -> anyhow::Result<()> {
    let input = serde_json::from_value(json!([
        {"type":"text","text":"Before"},
        {"type":"image","mimeType":"image/png","data":"eA=="},
        {"type":"resource","resource":{"text":"After","uri":"file:///example.txt"}}
    ]))?;
    let actual = message(input).map_err(|_| anyhow::anyhow!("invalid prompt"))?;
    assert_eq!(
        actual,
        ChatMessage::user_multimodal(vec![
            ContentPart::Text("Before".into()),
            ContentPart::Image {
                media_type: "image/png".into(),
                data: "eA==".into()
            },
            ContentPart::Text(out::embedded_file("file:///example.txt", "After")),
        ])
    );
    let audio =
        serde_json::from_value(json!([{"type":"audio","mimeType":"audio/wav","data":"eA=="}]))?;
    assert!(message(audio).is_err());
    Ok(())
}

#[test]
fn choices_distinguish_provider_instances_and_exclude_disabled_models() {
    let provider = |alias: &str, enabled: bool| Provider {
        alias: alias.into(),
        ready: true,
        enabled,
        models: vec![
            Model {
                id: "same".into(),
                choice: alias.into(),
                enabled: true,
                ..Model::default()
            },
            Model {
                id: "disabled".into(),
                enabled: false,
                ..Model::default()
            },
            Model {
                id: "unsupported".into(),
                status: ModelStatus::Unsupported,
                enabled: true,
                ..Model::default()
            },
        ],
        ..Provider::default()
    };
    let mut snapshot = Snapshot {
        default_choice: Some("b".into()),
        providers: vec![
            provider("a", true),
            provider("b", true),
            provider("c", false),
        ],
        ..Snapshot::default()
    };
    let value = json!(choices(&snapshot, None, None, ToolMode::Auto));
    assert_eq!(value[0]["currentValue"], "b");
    let find = |value: &Value, id: &str| {
        value[0]["options"]
            .as_array()
            .and_then(|options| options.iter().find(|o| o["value"] == id))
            .cloned()
    };
    for id in ["a", "b"] {
        assert!(find(&value, id).is_some());
    }
    for omitted in ["c", "disabled", "unsupported"] {
        assert!(find(&value, omitted).is_none());
    }

    snapshot.default_choice = None;
    let unselected = json!(choices(&snapshot, None, None, ToolMode::Auto));
    assert_eq!(unselected[0]["currentValue"], "");
    assert!(find(&unselected, "a").is_some());
    let explicit = json!(choices(&snapshot, Some("a"), None, ToolMode::Auto));
    assert_eq!(explicit[0]["currentValue"], "a");
    snapshot.default_choice = Some("b".into());

    for provider in &mut snapshot.providers {
        provider.endpoint = format!("https://{}.invalid", provider.alias);
        provider.alias = "Identical".to_owned();
    }
    let value = json!(choices(&snapshot, Some("gone"), None, ToolMode::Auto));
    assert_eq!(value[0]["currentValue"], "");

    for id in ["a", "b"] {
        let endpoint = format!("https://{id}.invalid");
        assert!(find(&value, id).is_some_and(|choice| {
            choice["name"]
                .as_str()
                .is_some_and(|name| name.contains(&endpoint))
                && choice["description"] == endpoint
        }));
    }
}

#[test]
fn picker_keeps_a_late_selection_and_disambiguates_against_hidden_models() {
    let snapshot = Snapshot {
        providers: vec![Provider {
            enabled: true,
            ready: true,
            endpoint: "local".into(),
            models: (0..300)
                .map(|i| Model {
                    id: format!("model-{}", i % 299),
                    choice: i.to_string(),
                    enabled: true,
                    ..Model::default()
                })
                .collect(),
            ..Provider::default()
        }],
        ..Snapshot::default()
    };
    let picker = json!(choices(&snapshot, Some("299"), None, ToolMode::Auto));
    assert_eq!(picker[0]["currentValue"], "299");
    assert_eq!(picker[0]["options"].as_array().map(Vec::len), Some(256));
    assert_eq!(picker[0]["options"][0]["value"], "299");
    assert!(
        picker[0]["options"][0]["name"]
            .as_str()
            .is_some_and(|s| s.contains("local"))
    );
}

#[tokio::test]
async fn selection_sync_failure_cannot_roll_back_a_published_model() -> anyhow::Result<()> {
    use super::super::effects::{Durability, Effects};
    let root = tempfile::tempdir()?;
    let path = root.path().join("session.json");
    let mut effects = Effects::open(&path, Arc::new(tempfile::tempfile()?), OpenMode::New)
        .map_err(|_| anyhow::anyhow!("open"))?;
    effects.durability = Arc::new(Durability::failing());
    let state: State =
        serde_json::from_value(json!({"cwd":"/work","version":1,"history":[],"choice":"old"}))?;
    let mut session = Session {
        resumed: false,
        sync_after_reply: false,
        id: "id".into(),
        profile: "simple",
        servers: vec![],
        builtins: None,
        jobs: None,
        circuits: Default::default(),
        circuit_revision: None,
        path: path.clone(),
        state,
        effects: Arc::new(effects),
    };
    let mut candidate = session.state.clone();
    candidate.choice = Some("new".into());
    assert!(session.save(candidate).await.is_err());
    assert!(session.effects.durability.failed());
    let disk: State = serde_json::from_slice(&std::fs::read(path)?)?;
    assert_eq!(disk.choice.as_deref(), Some("new"));
    assert_eq!(session.state.choice, disk.choice);
    Ok(())
}
