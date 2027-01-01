use {
    super::*,
    crate::protocol::{Auxiliary, AuxiliaryRole as Role, ModelStatus},
};

fn set(revision: u64, role: Role, choice: Option<&str>, consent: bool) -> Operation {
    Operation::Auxiliary {
        revision,
        role,
        choice: choice.map(str::to_owned),
        consent,
    }
}

#[tokio::test]
async fn auxiliary_models_are_opt_in_profile_specific_and_never_follow_fallbacks()
-> anyhow::Result<()> {
    let root = TempDir::new()?;
    let app = host(&root, "sheprd");
    let simple = host(&root, "simple");
    let (url, server) = mock(vec![("GET /v1/models", 200, MODELS, false); 2]).await?;
    let create = || Operation::Save {
        revision: 0,
        draft: draft(&url),
    };
    let saved = send(&app, create()).await?;
    let other = send(&simple, create()).await?;
    assert_eq!(saved.auxiliary, Some(Auxiliary::default()));
    let a = &saved.providers[0].models[0].choice;
    let b = &saved.providers[0].models[1].choice;
    let revision = saved.revision;
    for denied in [
        set(revision, Role::Compaction, Some(a), false),
        set(revision, Role::Vision, Some("first"), true),
        set(
            revision,
            Role::Titles,
            other.default_choice.as_deref(),
            true,
        ),
    ] {
        assert!(matches!(send(&app, denied).await, Err(Error::Auxiliary)));
    }
    let tuned = send(&app, Operation::Tune {
        revision,
        choice: a.clone(),
        tuning: crate::protocol::Tuning {
            fallbacks: vec![b.clone()],
            ..Default::default()
        },
    })
    .await?;
    let selected = send(&app, set(tuned.revision, Role::Compaction, Some(a), true)).await?;
    let selected = send(&app, set(selected.revision, Role::Vision, Some(b), true)).await?;
    let selected = send(&app, set(selected.revision, Role::Titles, Some(a), true)).await?;
    let expected = Auxiliary {
        compaction: Some(a.clone()),
        vision: Some(b.clone()),
        titles: Some(a.clone()),
    };
    assert_eq!(selected.auxiliary, Some(expected.clone()));
    assert_eq!(app.load()?.snapshot("sheprd").auxiliary, Some(expected));
    assert_eq!(
        simple.load()?.snapshot("simple").auxiliary,
        Some(Auxiliary::default())
    );
    assert!(matches!(
        send(&app, set(revision, Role::Titles, None, false)).await,
        Err(Error::Stale)
    ));
    let cleared = send(&app, set(selected.revision, Role::Titles, None, false)).await?;
    assert_eq!(
        cleared.auxiliary.as_ref().and_then(|v| v.titles.as_ref()),
        None
    );
    let disabled = send(&app, Operation::Model {
        revision: cleared.revision,
        choice: a.clone(),
        enabled: false,
        favorite: false,
        reasoning: None,
    })
    .await?;
    assert_eq!(
        disabled.auxiliary,
        Some(Auxiliary {
            vision: Some(b.clone()),
            ..Default::default()
        })
    );
    assert_eq!(disabled.default_choice.as_ref(), Some(b));
    let removed = send(&app, Operation::SignOut {
        revision: disabled.revision,
        id: saved.providers[0].id.clone(),
    })
    .await?;
    assert_eq!(removed.auxiliary, Some(Auxiliary::default()));
    server.await??;
    Ok(())
}

#[tokio::test]
async fn persisted_identity_includes_endpoint_model_account_generation_and_profile()
-> anyhow::Result<()> {
    let root = TempDir::new()?;
    let app = host(&root, "sheprd");
    let (url, server) = mock(vec![("GET /v1/models", 200, MODELS, false)]).await?;
    let saved = send(&app, Operation::Save {
        revision: 0,
        draft: draft(&url),
    })
    .await?;
    let selected = send(
        &app,
        set(
            saved.revision,
            Role::Titles,
            saved.default_choice.as_deref(),
            true,
        ),
    )
    .await?;
    let pin = selected.auxiliary.ok_or(Error::Missing)?;
    assert_eq!(pin.titles, saved.default_choice);
    let mut other = app.clone();
    other.profile = "simple".into();
    assert!(other.load()?.pins.is_empty());
    let mut original = app.load()?;
    original.accounts[0].provider.alias = "New label".into();
    original.clear_stale_auxiliary("sheprd");
    assert_eq!(original.auxiliary("sheprd"), pin);
    for field in [
        "slot",
        "endpoint",
        "instance",
        "id",
        "status",
        "duplicate",
        "disabled",
    ] {
        let mut changed = app.load()?;
        let account = &mut changed.accounts[0];
        match field {
            "slot" => account.slot = Some(uuid::Uuid::new_v4()),
            "endpoint" => account.provider.endpoint.push_str("/moved"),
            "instance" => account.provider.id = uuid::Uuid::new_v4().to_string(),
            "id" => account.provider.models[0].id = "replaced".into(),
            "status" => account.provider.models[0].status = ModelStatus::Unsupported,
            "duplicate" => account
                .provider
                .models
                .push(account.provider.models[0].clone()),
            "disabled" => account.provider.enabled = false,
            _ => unreachable!(),
        }
        changed.clear_stale_auxiliary("sheprd");
        assert!(changed.pins.is_empty(), "{field}");
    }
    server.await??;
    Ok(())
}
