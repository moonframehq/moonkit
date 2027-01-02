use {
    super::*,
    crate::{
        protocol::{Model, ModelStatus, Operation, Provider},
        providers::credentials::Store,
    },
    uuid::Uuid,
};

#[tokio::test]
async fn local_capability_and_consent_are_checked_before_service_access() -> Result<()> {
    let root = tempfile::tempdir()?;
    let host = Host {
        dir: root.path().join("simple"),
        profile: "simple".into(),
        store: Store::File,
    };
    assert_eq!(host.load()?.snapshot("simple").supports_local, AVAILABLE);
    for action in [
        LocalAction::Download {
            backend: "GGUF".into(),
            id: "org/repo".into(),
            filename: Some("file.gguf".into()),
            consent: false,
        },
        LocalAction::Search {
            backend: "GGUF".into(),
            query: "fixture".into(),
            consent: false,
        },
        LocalAction::Remove {
            id: "model".into(),
            consent: false,
        },
    ] {
        let result = host
            .execute(
                Operation::Local {
                    revision: 0,
                    action,
                },
                &CancellationToken::new(),
                &|_| Ok(()),
                None,
            )
            .await;
        let Err(error) = result else {
            panic!("unapproved local operation succeeded");
        };
        assert!(
            matches!(error.event(), Event::Error { code, .. } if code == if AVAILABLE { "consent" } else { "unavailable" })
        );
    }
    assert!(host.load()?.accounts.is_empty());
    Ok(())
}

#[tokio::test]
async fn local_pin_is_isolated_from_remote_operations_and_arbitrary_paths() -> Result<()> {
    let root = tempfile::tempdir()?;
    let host = Host {
        dir: root.path().join("simple"),
        profile: "simple".into(),
        store: Store::File,
    };
    let entry = LocalModelEntry::custom_gguf("org/repo", "model.gguf")?;
    let id = Uuid::new_v4().to_string();
    let choice = Uuid::new_v4().to_string();
    let mut state = Settings::default();
    state.accounts.push(Account {
        provider: Provider {
            id: id.clone(),
            kind: KIND.into(),
            enabled: true,
            ready: true,
            endpoint: endpoint(Backend::Gguf).into(),
            models: vec![Model {
                choice: choice.clone(),
                id: entry.id().into(),
                enabled: true,
                status: ModelStatus::Untested,
                ..Model::default()
            }],
            ..Provider::default()
        },
        local: Some(entry.clone()),
        slot: None,
        oauth: false,
    });
    state.ensure_default();
    let token = CancellationToken::new();
    state = host.commit(state, None, &token).await?;
    let mut saved = serde_json::to_value(&state)?;
    saved["pins"] = serde_json::json!([{
        "role": crate::protocol::AuxiliaryRole::Titles, "profile": "simple",
        "choice": choice, "instance": id, "kind": KIND, "model": entry.id(),
        "endpoint": endpoint(Backend::Gguf), "slot": null
    }]);
    let mut loaded = host.decode(&serde_json::to_vec(&saved)?)?;
    assert_eq!(loaded.auxiliary("simple").titles.is_some(), AVAILABLE);
    assert_eq!(serde_json::to_value(&loaded)?["pins"], saved["pins"]);
    loaded.accounts.clear();
    loaded.clear_stale_auxiliary("simple");
    assert!(loaded.pins.is_empty());
    let revision = state.revision;
    for op in [
        Operation::Refresh {
            revision,
            id: id.clone(),
        },
        Operation::Remove {
            revision,
            id: id.clone(),
        },
        Operation::Detect {
            revision,
            id: id.clone(),
            billable: true,
            model: None,
        },
        Operation::Tune {
            revision,
            choice: choice.clone(),
            tuning: Default::default(),
        },
    ] {
        assert!(matches!(
            host.execute(op, &token, &|_| Ok(()), None).await,
            Err(Error::Missing)
        ));
    }
    check_resolution(&host, &choice, &id, &entry).await?;
    state.accounts[0].local = Some(serde_json::from_value(
        serde_json::json!({"model_id":entry.id(),"model_path":"/untrusted.gguf"}),
    )?);
    assert!(matches!(state.validate_local(), Err(Error::Invalid)));
    Ok(())
}

#[cfg(all(unix, feature = "local"))]
async fn check_resolution(
    host: &Host,
    choice: &str,
    id: &str,
    entry: &LocalModelEntry,
) -> Result<()> {
    let saved = host.load()?;
    let (account, model) = saved.resolve(Some(choice))?;
    let validated = account.local.as_ref().ok_or(Error::Missing)?;
    let resolved = crate::local_models::resolve(&host.profile, &account.provider.id, validated)?;
    assert_eq!(resolved.name(), id);
    assert_eq!(resolved.id(), model.id);
    assert_eq!(resolved.context_window(), 2048);
    assert_eq!(model.id, entry.id());
    Ok(())
}

#[cfg(not(all(unix, feature = "local")))]
async fn check_resolution(host: &Host, choice: &str, _: &str, _: &LocalModelEntry) -> Result<()> {
    let resolved = super::super::resolve_on(host.clone(), Some(choice)).await;
    assert!(matches!(resolved, Err(Error::Unavailable)));
    assert!(!host.load()?.snapshot("simple").providers[0].ready);
    Ok(())
}
