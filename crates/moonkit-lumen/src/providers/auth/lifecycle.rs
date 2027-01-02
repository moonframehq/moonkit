//! All issuer addresses are constructed by the fixture, never from a
//! settings document. The real host only supplies built-in registrations.
use std::{fs, path::Path, time::Duration};

use {
    crate::{
        protocol::{Draft, Operation},
        providers::credentials::Store,
    },
    secrecy::ExposeSecret,
    tokio::{
        io::AsyncWriteExt,
        net::{TcpListener, TcpStream},
        process::Command,
        time::timeout,
    },
    uuid::Uuid,
};

use {
    super::*,
    crate::providers::{settings::Settings, tests::receive},
};

impl Host {
    async fn access(
        &self,
        account: &Account,
        revision: u64,
        cancel: &CancellationToken,
        client: Option<&OAuthClient>,
    ) -> Result<Access> {
        self.access_using(account, revision, cancel, client, &Transport::default())
            .await
    }
}

const ROTATED: &str = r#"{"access_token":"renewed","refresh_token":"second","expires_in":3600}"#;

fn profile(root: &Path) -> Host {
    Host {
        profile: "simple".into(),
        dir: root.join("simple"),
        store: Store::File,
    }
}

fn issuer(port: u16) -> Result<(OAuthClient, SecretString)> {
    let mut config = OAuthClient::defaults("openai-codex")?;
    config.token_url = format!("http://127.0.0.1:{port}/token");
    let secret = serde_json::json!({
        "provider":"openai-codex", "token_url": config.token_url,
        "client_id":config.client_id, "account_id":"fixture-account",
        "access_token":"expired","refresh_token":"first","expires_at":1,
    });
    let client = OAuthClient::with_config("openai-codex", None, config, Default::default())?;
    Ok((client, secret.to_string().into()))
}

async fn seed(host: &Host, port: u16) -> Result<(OAuthClient, Account)> {
    let mut account = Account::draft(
        Draft {
            kind: "openai-codex".into(),
            alias: "Synthetic".into(),
            ..Draft::default()
        },
        None,
        true,
        false,
    )?;
    account.slot = Some(Uuid::new_v4());
    let (client, secret) = issuer(port)?;
    let mut state = Settings::default();
    state.accounts.push(account.clone());
    host.commit(
        state,
        Some((account.provider.id.clone(), secret)),
        &CancellationToken::new(),
    )
    .await?;
    Ok((client, account))
}

async fn request(listener: &TcpListener) -> anyhow::Result<TcpStream> {
    let (socket, bytes) = timeout(
        Duration::from_secs(10),
        receive(listener, "POST /token ", false),
    )
    .await??;
    let body = url::form_urlencoded::parse(&bytes);
    assert!(
        body.clone()
            .any(|(key, value)| key == "grant_type" && value == "refresh_token")
    );
    assert!(
        body.clone()
            .any(|(key, value)| key == "refresh_token" && value == "first")
    );
    Ok(socket)
}

async fn respond(mut socket: TcpStream, status: u16, body: &str) -> anyhow::Result<()> {
    let headers = format!(
        "HTTP/1.1 {status} Fixture\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );
    socket.write_all(headers.as_bytes()).await?;
    Ok(())
}

#[tokio::test]
async fn competing_processes_reload_one_rotation_for_the_same_slot() -> anyhow::Result<()> {
    const ROOT: &str = "SHEPRD_TEST_REFRESH_PROFILE";
    const PORT: &str = "SHEPRD_TEST_REFRESH_PORT";
    const READY: &str = "SHEPRD_TEST_REFRESH_READY";
    if let Some(root) = std::env::var_os(ROOT) {
        let host = profile(Path::new(&root));
        let state = host.load()?;
        let (client, _) = issuer(std::env::var(PORT)?.parse()?)?;
        let _ready =
            TcpStream::connect(("127.0.0.1", std::env::var(READY)?.parse::<u16>()?)).await?;
        let access = host
            .access(
                &state.accounts[0],
                state.revision,
                &CancellationToken::new(),
                Some(&client),
            )
            .await?;
        assert!(access.key.is_some_and(|k| k.expose_secret() == "renewed"));
        return Ok(());
    }
    let root = tempfile::tempdir()?;
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let ready = TcpListener::bind("127.0.0.1:0").await?;
    let port = listener.local_addr()?.port();
    let host = profile(root.path());
    let (_, account) = seed(&host, port).await?;
    let slot = account.slot.ok_or(Error::Invalid)?;
    let guard = host
        .lock(&format!("refresh-{slot}.lock"), &CancellationToken::new())
        .await?;
    let binary = crate::providers::tests::test_binary()?;
    let launch = || {
        Command::from(crate::platform::command(&binary))
            .args(["--exact","providers::auth::lifecycle::competing_processes_reload_one_rotation_for_the_same_slot"])
            .env(ROOT,root.path())
            .env(PORT, port.to_string())
            .env(READY,ready.local_addr()?.port().to_string())
            .kill_on_drop(true).spawn()
    };
    let mut first = launch()?;
    let mut second = launch()?;
    for _ in 0..2 {
        timeout(Duration::from_secs(15), ready.accept()).await??;
    }
    drop(guard);
    let socket = request(&listener).await?;
    drop(listener);
    respond(socket, 200, ROTATED).await?;
    assert!(
        timeout(Duration::from_secs(10), first.wait())
            .await??
            .success()
    );
    assert!(
        timeout(Duration::from_secs(10), second.wait())
            .await??
            .success()
    );
    assert_eq!(host.load()?.revision, 1);
    let stored = host.read_secret(&account)?;
    let decoded = OAuthTokens::decode_secret(stored.expose_secret())?;
    assert!(decoded.access_token() == "renewed");
    assert!(stored.expose_secret().contains("second"));
    let settings = fs::read_to_string(host.dir.join("settings.json"))?;
    for material in ["fixture-account", "renewed", "second", "expired"] {
        assert!(!settings.contains(material));
    }
    Ok(())
}

#[tokio::test]
async fn late_rotation_cannot_resurrect_or_overwrite_replaced_credentials() -> anyhow::Result<()> {
    for replace in [true, false] {
        let root = tempfile::tempdir()?;
        let host = profile(root.path());
        let cancel = CancellationToken::new();
        let listener = TcpListener::bind("127.0.0.1:0").await?;
        let port = listener.local_addr()?.port();
        let (client, account) = seed(&host, port).await?;
        let revoke = async {
            let socket = request(&listener).await?;
            let id = account.provider.id.clone();
            if replace {
                let mut state = host.load()?;
                state.account_mut(&id)?.slot = Some(Uuid::new_v4());
                let (_, secret) = issuer(port)?;
                host.commit(state, Some((id, secret)), &cancel).await?;
            } else {
                host.execute(
                    Operation::SignOut { revision: 1, id },
                    &cancel,
                    &|_| Ok(()),
                    None,
                )
                .await?;
            }
            respond(socket, 200, ROTATED).await
        };
        let (result, change) =
            tokio::join!(host.access(&account, 1, &cancel, Some(&client)), revoke);
        change?;
        assert!(matches!(result, Err(Error::Stale)));
        assert!(matches!(host.read_secret(&account), Err(Error::NeedsKey)));
        let now = host.load()?;
        assert_eq!(now.revision, 2);
        let current = now.account(&account.provider.id)?;
        if replace {
            assert!(
                host.read_secret(current)?
                    .expose_secret()
                    .contains("expired")
            );
        } else {
            assert!(current.slot.is_none() && !current.provider.ready);
        }
        // Another resolver still holding the old Account must not send
        // anything to the issuer, even if old credential cleanup failed.
        host.save_secret(&account, Some(&issuer(port)?.1))?;
        let stale = host.access(&account, 1, &cancel, Some(&client)).await;
        assert!(matches!(stale, Err(Error::Stale)));
    }
    Ok(())
}

#[tokio::test]
async fn refresh_errors_and_cancellation_leave_the_original_credential_intact() -> anyhow::Result<()>
{
    let root = tempfile::tempdir()?;
    let host = profile(root.path());
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let (client, account) = seed(&host, listener.local_addr()?.port()).await?;
    let old = host.read_secret(&account)?;
    for status in [400, 0] {
        let cancel = CancellationToken::new();
        let server = async {
            let socket = request(&listener).await?;
            if status == 0 {
                cancel.cancel();
                return Ok(());
            }
            respond(
                socket,
                status,
                r#"{"error":"invalid_grant","description":"private-response"}"#,
            )
            .await
        };
        let (result, server) =
            tokio::join!(host.access(&account, 1, &cancel, Some(&client)), server);
        server?;
        let error = result.err().ok_or(Error::Invalid)?;
        if status == 0 {
            assert!(matches!(
                error,
                Error::Setup(moonkit_provider_setup::Error::Cancelled)
            ));
        } else {
            assert!(matches!(
                error,
                Error::Setup(moonkit_provider_setup::Error::LoginRequired)
            ));
        }
        assert!(!serde_json::to_string(&error.event())?.contains("private-response"));
        assert!(host.read_secret(&account)?.expose_secret() == old.expose_secret());
        assert_eq!(host.load()?.revision, 1);
    }
    Ok(())
}

#[tokio::test]
async fn unrelated_edit_keeps_rotated_token_but_rejects_the_stale_turn() -> anyhow::Result<()> {
    let root = tempfile::tempdir()?;
    let host = profile(root.path());
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let (client, account) = seed(&host, listener.local_addr()?.port()).await?;
    let cancel = CancellationToken::new();
    let rename = async {
        let socket = request(&listener).await?;
        let mut state = host.load()?;
        state.accounts[0].provider.alias = "Renamed".into();
        host.commit(state, None, &cancel).await?;
        respond(socket, 200, ROTATED).await
    };
    let (result, changed) = tokio::join!(host.access(&account, 1, &cancel, Some(&client)), rename);
    changed?;
    assert!(matches!(result, Err(Error::Stale)));
    drop(listener);
    let state = host.load()?;
    assert_eq!(state.accounts[0].provider.alias, "Renamed");
    let access = host
        .access(&state.accounts[0], state.revision, &cancel, Some(&client))
        .await?;
    assert!(
        access
            .key
            .is_some_and(|value| value.expose_secret() == "renewed")
    );
    Ok(())
}

#[tokio::test]
async fn dropping_the_refresh_waiter_does_not_drop_a_pending_rotation() -> anyhow::Result<()> {
    let root = tempfile::tempdir()?;
    let host = profile(root.path());
    let (_, account) = seed(&host, 19102).await?;
    let name = format!("refresh-{}.lock", account.slot.ok_or(Error::Invalid)?);
    let cancel = CancellationToken::new();
    let rotation = host.lock(&name, &cancel).await?;
    let settings = host.lock("settings.lock", &cancel).await?;
    drop(host.persist_rotation(account.clone(), 1, "replacement".into(), rotation));
    drop(settings);
    let _next = host.lock(&name, &cancel).await?;
    assert_eq!(host.read_secret(&account)?.expose_secret(), "replacement");
    Ok(())
}
