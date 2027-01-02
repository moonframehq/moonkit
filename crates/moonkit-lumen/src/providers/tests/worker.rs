use {
    super::*,
    crate::providers::settings::{Account, Settings},
    moonkit_providers::DiscoveredModel,
    std::{hint::black_box, time::Instant},
    uuid::Uuid,
};

async fn seed(host: &Host, count: usize, keyed: bool) -> Result<Settings> {
    let mut account = Account::draft(draft("http://127.0.0.1:19100/v1"), None, false, keyed)?;
    let secret = keyed.then(|| {
        account.slot = Some(Uuid::new_v4());
        (account.provider.id.clone(), "disposable".into())
    });
    account.update_models(
        (0..count)
            .map(|i| DiscoveredModel::new(format!("model-{i}"), "Display"))
            .collect(),
        None,
    )?;
    let mut state = Settings::default();
    state.accounts.push(account);
    state.ensure_default();
    host.commit(state, secret, &CancellationToken::new()).await
}

/// Isolate host overhead from model / tool work. No network, system
/// credentials or production profile. Time repeated reads including policy.
#[tokio::test]
#[ignore = "manual provider settings microbenchmark"]
async fn profile_settings() -> anyhow::Result<()> {
    for (count, keyed) in [(1, false), (1, true), (256, true)] {
        let root = TempDir::new()?;
        let host = host(&root, "sheprd");
        let state = seed(&host, count, keyed).await?;
        let account = &state.accounts[0];
        let start = Instant::now();
        for _ in 0..500 {
            black_box(host.current()?.worker_snapshot(&host.profile));
        }
        let snapshots = start.elapsed();
        let start = Instant::now();
        if keyed {
            for _ in 0..100 {
                black_box(host.read_secret(account)?);
            }
        }
        let credentials = start.elapsed();
        let start = Instant::now();
        with_session(async {
            for _ in 0..100 {
                black_box(resolve_on(host.clone(), None).await?);
            }
            Ok::<_, Error>(())
        })
        .await?;
        eprintln!(
            "{count} models, keyed={keyed}, 500 snapshots {snapshots:?}, 100 credential reads {credentials:?}, 100 resolutions {:?}",
            start.elapsed()
        );
    }
    Ok(())
}

#[tokio::test]
async fn warm_reads_check_file_contents_permissions_and_deletion() -> anyhow::Result<()> {
    use std::fs;
    let root = TempDir::new()?;
    let host = host(&root, "sheprd");
    let mut settings = seed(&host, 1, false).await?;
    let path = host.dir.join("settings.json");
    let original = host.current()?;
    assert_eq!(original.resolve(None)?.1.id, "model-0");
    let mut public = settings.snapshot(&host.profile);
    assert!(!public.catalog.is_empty());
    public.catalog.clear();
    assert_eq!(original.worker_snapshot(&host.profile), public);
    let len = fs::metadata(&path)?.len();
    let model = &mut settings.accounts[0].provider.models[0];
    model.id = "model-1".into();
    fs::write(&path, serde_json::to_vec(&settings)?)?;
    assert_eq!(fs::metadata(&path)?.len(), len);
    let edited = host.current()?;
    assert_eq!(edited.revision, original.revision);
    assert_eq!(edited.resolve(None)?.1.id, "model-1");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        fs::set_permissions(&path, fs::Permissions::from_mode(0o644))?;
        assert!(matches!(host.current(), Err(Error::Private(_))));
        fs::set_permissions(&path, fs::Permissions::from_mode(0o600))?;
    }
    let model = &mut settings.accounts[0].provider.models[0];
    model.tuning.fallbacks.push(model.choice.clone());
    fs::write(&path, serde_json::to_vec(&settings)?)?;
    assert!(matches!(host.current(), Err(Error::Route)));
    fs::remove_file(path)?;
    assert!(matches!(resolve_on(host, None).await, Err(Error::Missing)));
    Ok(())
}

#[tokio::test]
async fn pool_is_scoped_to_the_session_and_exact_account() -> anyhow::Result<()> {
    use super::super::worker::connection;

    let root = TempDir::new()?;
    let host = host(&root, "simple");
    let settings = seed(&host, 1, true).await?;
    let account = &settings.accounts[0];
    let revision = settings.revision;
    let original = with_session(async {
        let first = connection(&host, account, revision)?;
        assert!(Arc::ptr_eq(&first, &connection(&host, account, revision)?));
        assert!(!Arc::ptr_eq(
            &first,
            &connection(&host, account, revision + 1)?
        ));
        let mut other = account.clone();
        let previous = connection(&host, &other, revision)?;
        other.slot = Some(Uuid::new_v4());
        let replaced = connection(&host, &other, revision)?;
        assert!(!Arc::ptr_eq(&previous, &replaced));
        other.provider.endpoint.push_str("/changed");
        let moved = connection(&host, &other, revision)?;
        assert!(!Arc::ptr_eq(&replaced, &moved));
        let mut second = host.clone();
        second.profile = "sheprd".into();
        assert!(!Arc::ptr_eq(
            &moved,
            &connection(&second, &other, revision)?
        ));
        connection(&host, account, revision)
    })
    .await?;
    let fresh = with_session(async { connection(&host, account, revision) }).await?;
    assert!(!Arc::ptr_eq(&original, &fresh));
    Ok(())
}

#[tokio::test]
async fn warm_https_resolution_still_reads_the_current_credential_and_rejects_revocation()
-> anyhow::Result<()> {
    use secrecy::ExposeSecret as _;
    let root = TempDir::new()?;
    let host = host(&root, "sheprd");
    let mut state = seed(&host, 1, true).await?;
    let account = &mut state.accounts[0];
    account.provider.endpoint = "https://example.invalid/v1".into();
    account.slot = Some(Uuid::new_v4());
    let id = account.provider.id.clone();
    let cancel = CancellationToken::new();
    let state = host
        .commit(state, Some((id, "first".into())), &cancel)
        .await?;
    let account = &state.accounts[0];
    with_session(async {
        // Resolve to an HTTPS client only. Never send a request.
        let initial = host.endpoint(account, state.revision, &cancel).await?;
        assert!(initial.key.is_some_and(|s| s.expose_secret() == "first"));
        host.save_secret(account, Some(&"rotated".into()))?;
        let rotated = host.endpoint(account, state.revision, &cancel).await?;
        assert!(rotated.key.is_some_and(|s| s.expose_secret() == "rotated"));
        host.save_secret(account, None)?;
        assert!(matches!(
            resolve_on(host.clone(), None).await,
            Err(Error::NeedsKey)
        ));
        Ok::<_, Error>(())
    })
    .await?;
    Ok(())
}

#[tokio::test]
async fn approval_rejects_external_edits_even_with_the_same_revision_and_choice()
-> anyhow::Result<()> {
    let root = TempDir::new()?;
    let host = host(&root, "sheprd");
    let mut settings = seed(&host, 1, false).await?;
    let approved = host.current()?.policy;
    let choice = settings.default_choice.as_deref();
    let path = host.dir.join("settings.json");
    settings.accounts[0].provider.endpoint = "http://127.0.0.1:19101/v1".into();
    std::fs::write(&path, serde_json::to_vec(&settings)?)?;
    assert!(matches!(
        resolve_checked(host.clone(), choice, approved).await,
        Err(Error::Stale)
    ));
    let approved = host.current()?.policy;
    settings.accounts[0].slot = Some(Uuid::new_v4());
    std::fs::write(&path, serde_json::to_vec(&settings)?)?;
    assert!(matches!(
        resolve_checked(host, choice, approved).await,
        Err(Error::Stale)
    ));
    Ok(())
}
