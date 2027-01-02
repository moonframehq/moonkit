use {
    super::*,
    crate::protocol::{Auxiliary, ModelStatus, Provider},
};

#[test]
fn local_chats_reject_network_auxiliary_preferences_for_every_scope() -> anyhow::Result<()> {
    let account = |kind: &str| Provider {
        kind: kind.into(),
        ready: true,
        enabled: true,
        models: vec![Model {
            enabled: true,
            choice: kind.into(),
            status: ModelStatus::Untested,
            ..Default::default()
        }],
        ..Default::default()
    };
    let snapshot = Snapshot {
        providers: vec![account("local-llm"), account("custom")],
        auxiliary: Some(Auxiliary {
            compaction: Some("custom".into()),
            titles: Some("custom".into()),
            vision: Some("custom".into()),
        }),
        ..Default::default()
    };
    for (kind, enabled) in [("local-llm", false), ("custom", true)] {
        let (source, _) =
            find(&snapshot, kind).ok_or_else(|| anyhow::anyhow!("Missing fixture model"))?;
        let choices = Choices::from_snapshot(&snapshot, &source);
        assert_eq!(choices.summary.is_some(), enabled);
        assert_eq!(choices.titles.is_some(), enabled);
        assert_eq!(choices.vision.is_some(), enabled);
    }
    Ok(())
}
