//! Always inject the credential source. Tests may run under a developer's
//! ordinary account and must never evaluate any real import.
use {super::*, std::cell::RefCell};

fn option(kind: &str, source: &str) -> Result<ImportSource> {
    options()
        .into_iter()
        .find(|r| r.kind == kind && r.source == source)
        .ok_or(Error::Import)
}

#[test]
fn check_review_and_consent_before_touching_any_source() -> Result<()> {
    let selected = option("openai", "env:OPENAI_API_KEY")?;
    let forbidden = |input, consent| {
        read_approved(
            input,
            "Example".into(),
            consent,
            |_| panic!("unapproved read"),
            || panic!("unapproved read"),
        )
    };
    assert!(forbidden(selected.clone(), false).is_err());
    for bad in [
        ImportSource {
            kind: "anthropic".into(),
            ..selected.clone()
        },
        ImportSource {
            audience: "https://api.openai.com.evil.invalid/v1".into(),
            ..selected.clone()
        },
        ImportSource {
            audience: "https://api.openai.com/v1/subpath".into(),
            ..selected.clone()
        },
        ImportSource {
            source: "env:ARBITRARY_SECRET".into(),
            ..selected.clone()
        },
        ImportSource {
            source: CODEX.into(),
            ..selected.clone()
        },
        ImportSource {
            source: "env:PROVIDER+UNKNOWN".into(),
            ..selected.clone()
        },
        ImportSource {
            source: "env:OPENAI_API_KEY".into(),
            kind: "custom".into(),
            ..selected.clone()
        },
    ] {
        assert!(forbidden(bad, true).is_err());
    }
    Ok(())
}

#[test]
fn environment_import_reads_only_the_reviewed_source_and_pair() -> Result<()> {
    let review = option("openai", "env:MOLTIS_PROVIDER+API_KEY")?;
    let reads = RefCell::new(Vec::new());
    let key = |name: &str| {
        reads.borrow_mut().push(name.to_owned());
        match name {
            "MOLTIS_PROVIDER" => Some("openai".into()),
            "API_KEY" => Some("fixture-key".into()),
            _ => panic!("unselected source"),
        }
    };
    let (account, secret) = read_approved(review.clone(), "Example".into(), true, key, || {
        panic!("unselected source")
    })?;
    assert!(secret.expose_secret() == "fixture-key");
    assert_eq!(*reads.borrow(), ["MOLTIS_PROVIDER", "API_KEY"]);
    assert_eq!(account.provider.endpoint, review.audience);
    assert!(account.provider.has_key);
    assert!(!account.oauth);
    let saved = serde_json::to_string(&account)?;
    assert!(!saved.contains("fixture-key"));
    assert!(
        read_approved(
            review,
            "Example".into(),
            true,
            |name| {
                assert_eq!(name, "MOLTIS_PROVIDER");
                Some("anthropic".into())
            },
            || panic!("unselected source")
        )
        .is_err()
    );
    Ok(())
}

#[test]
fn advertised_provider_keys_bind_to_their_reviewed_https_api_roots() -> Result<()> {
    for item in options()
        .into_iter()
        .filter(|item| item.source.starts_with("env:") && !item.source.contains('+'))
    {
        assert!(item.audience.starts_with("https://"));
        let (account, secret) = read_approved(
            item.clone(),
            "Fixture".into(),
            true,
            |name| {
                assert_eq!(item.source, format!("env:{name}"));
                Some("fixture-only".into())
            },
            || panic!("no file"),
        )?;
        assert_eq!(account.provider.endpoint, item.audience);
        assert!(secret.expose_secret() == "fixture-only");
    }
    Ok(())
}

#[cfg(unix)]
#[tokio::test]
async fn import_a_private_cli_fixture_and_reject_unsafe_links_without_modifying_it()
-> anyhow::Result<()> {
    use {
        crate::providers::{credentials::Store, settings::Settings, store::Host},
        moonkit_provider_setup::CancellationToken,
        std::{
            fs,
            os::unix::fs::{PermissionsExt, symlink},
        },
    };

    let dir = tempfile::tempdir()?;
    let home = dir.path();
    let cli = home.join(".codex");
    fs::create_dir(&cli)?;
    fs::set_permissions(&cli, fs::Permissions::from_mode(0o700))?;
    let path = cli.join("auth.json");
    let raw = r#"{"tokens":{"account_id":"account-fixture","access_token":"synthetic-only","refresh_token":"synthetic-refresh"}}"#;
    fs::write(&path, raw)?;
    fs::set_permissions(&path, fs::Permissions::from_mode(0o600))?;
    let review = option("openai-codex", CODEX)?;
    let (mut account, secret) = read_approved(
        review,
        "Example".into(),
        true,
        |_| panic!("no environment"),
        || codex_file(home),
    )?;
    assert!(account.oauth);
    let _ = account.connect(Some(&secret))?;
    let host = Host {
        profile: "simple".into(),
        dir: home.join("private"),
        store: Store::File,
    };
    account.slot = Some(uuid::Uuid::new_v4());
    let id = account.provider.id.clone();
    let mut state = Settings::default();
    state.accounts.push(account);
    host.commit(state, Some((id.clone(), secret)), &CancellationToken::new())
        .await?;
    let restored = host.load()?;
    let saved = restored.account(&id)?;
    let _ = saved.connect(Some(&host.read_secret(saved)?))?;
    let mut other = host.clone();
    other.profile = "sheprd".into();
    assert!(other.read_secret(saved).is_err());
    let snapshot = serde_json::to_string(&restored.snapshot("simple"))?;
    let settings = fs::read_to_string(host.dir.join("settings.json"))?;
    for value in ["synthetic-only", "synthetic-refresh", "account-fixture"] {
        assert!(!settings.contains(value) && !snapshot.contains(value));
    }
    assert!(fs::read_to_string(&path)? == raw);
    fs::set_permissions(&path, fs::Permissions::from_mode(0o644))?;
    assert!(codex_file(home).is_err());
    fs::set_permissions(&path, fs::Permissions::from_mode(0o600))?;
    fs::hard_link(&path, home.join("linked"))?;
    assert!(codex_file(home).is_err());
    fs::remove_file(&path)?;
    symlink(home.join("linked"), &path)?;
    assert!(codex_file(home).is_err());
    fs::remove_file(&path)?;
    fs::remove_dir(&cli)?;
    symlink(home, &cli)?;
    assert!(codex_file(home).is_err());
    Ok(())
}
