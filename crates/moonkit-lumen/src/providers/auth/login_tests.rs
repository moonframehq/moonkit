//! The settings service with a task-scoped loopback issuer, a real callback
//! listener and a disposable credential store. No env var or request field
//! can change the issuer, even when these tests run in parallel.
use {
    super::*,
    crate::{
        protocol::{Operation, Provider, Snapshot},
        providers::{credentials::Store, read_callback, read_request, tests::receive},
    },
    std::{cell::RefCell, io, net::SocketAddr, time::Duration},
    tempfile::TempDir,
    tokio::{
        io::{AsyncReadExt, AsyncWriteExt},
        net::{TcpListener, TcpStream},
        sync::oneshot,
        time::timeout,
    },
    url::Url,
};

const TOKEN: &str = r#"{"access_token":"fixture-secret","account_id":"fixture-account","refresh_token":"fixture-rotation","expires_in":3600}"#;
const DEVICE: &str = r#"{"device_code":"fixture-device","user_code":"TEST-1234","verification_uri":"https://auth.kimi.com/device","interval":1}"#;
const MODELS: &str = r#"{"data":[{"id":"fixture-model"}]}"#;

tokio::task_local! {
    pub(super) static ISSUER: Issuer;
}

pub(super) struct Issuer {
    address: SocketAddr,
    callback: SocketAddr,
    reservation: RefCell<Option<TcpListener>>,
}

impl Issuer {
    pub(super) fn base(&self) -> String {
        format!("http://{}", self.address)
    }

    pub(super) fn client(&self, provider: &Provider) -> Result<OAuthClient> {
        // GitHub's second exchange is private to Moonkit and covered by
        // its own in-crate fixture. Never route test tokens there.
        assert!(matches!(
            provider.kind.as_str(),
            "openai-codex" | "kimi-code"
        ));
        let mut config = OAuthClient::defaults(&provider.kind)?;
        config.token_url = format!("{}/token", self.base());
        if provider.kind == "openai-codex" {
            config.redirect_uri = format!("http://{}/auth/callback", self.callback);
        } else {
            config.auth_url = format!("{}/device", self.base());
        }
        let client = OAuthClient::with_config(
            &provider.kind,
            Some(&provider.id),
            config,
            Default::default(),
        )?;
        // Reserve the callback port through fixture and client setup. The
        // next operation in automatic login binds the real listener.
        drop(self.reservation.take());
        Ok(client)
    }
}

async fn fixture<F, Fut>(profile: &str, test: F) -> anyhow::Result<()>
where
    F: FnOnce(Host, TcpListener) -> Fut,
    Fut: Future<Output = anyhow::Result<()>>,
{
    let home = TempDir::new()?;
    let host = Host {
        dir: home.path().join(profile),
        profile: profile.into(),
        store: Store::File,
    };
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let reservation = TcpListener::bind("127.0.0.1:0").await?;
    let issuer = Issuer {
        address: listener.local_addr()?,
        callback: reservation.local_addr()?,
        reservation: RefCell::new(Some(reservation)),
    };
    timeout(
        Duration::from_secs(10),
        ISSUER.scope(issuer, test(host, listener)),
    )
    .await?
}

async fn reply(mut socket: TcpStream, body: &str) -> io::Result<()> {
    let response = format!(
        "HTTP/1.1 200 OK\r\nConnection: close\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{body}",
        body.len()
    );
    socket.write_all(response.as_bytes()).await
}

async fn grant(listener: &TcpListener, kind: &str) -> io::Result<()> {
    let (socket, body) = receive(listener, "POST /token ", false).await?;
    let params: std::collections::HashMap<_, _> =
        url::form_urlencoded::parse(&body).into_owned().collect();
    match kind {
        "openai-codex" => {
            assert_eq!(params["code"], "fixture-code");
            assert_eq!(params["grant_type"], "authorization_code");
            assert_eq!(params["code_verifier"].len(), 43);
        },
        "kimi-code" => {
            assert_eq!(params["device_code"], "fixture-device");
            assert_eq!(
                params["grant_type"],
                "urn:ietf:params:oauth:grant-type:device_code"
            );
        },
        _ => unreachable!(),
    }
    reply(socket, TOKEN).await
}

fn public_only(text: &str) {
    for secret in [
        "fixture-code",
        "fixture-device",
        "fixture-secret",
        "fixture-rotation",
        "fixture-account",
        "TEST-1234",
        "code_challenge",
        "auth/callback",
        "oauth/authorize",
    ] {
        assert!(!text.contains(secret));
    }
}

#[derive(Clone, Copy)]
enum Flow {
    Auto,
    Paste,
    Device,
}

async fn login(host: &Host, flow: Flow, cancel: &CancellationToken) -> Result<Snapshot> {
    let state = host.load()?;
    let kind = match flow {
        Flow::Auto | Flow::Paste => "openai-codex",
        Flow::Device => "kimi-code",
    };
    let manual = matches!(flow, Flow::Paste);
    let mut line = serde_json::to_vec(&serde_json::json!({
        "version": 1, "profile": host.profile, "revision": state.revision,
        "op": if manual { "oauth_manual" } else { "oauth" },
        "draft": {"kind":kind,"alias":"Fixture","id":state.accounts.first().map(|a| &a.provider.id)}
    }))?;
    line.push(b'\n');
    let request = read_request(line.as_slice())?;
    let (post, callback) = oneshot::channel();
    let (send, prompt) = oneshot::channel();
    let send = RefCell::new(Some(send));
    let emit = |event| {
        if let Event::Login {
            url,
            code,
            expires_in,
        } = event
        {
            assert!(expires_in > 0);
            let tx = send.borrow_mut().take().ok_or(Error::Protocol)?;
            return tx.send((url, code)).map_err(|_| Error::Cancelled);
        }
        public_only(&serde_json::to_string(&event)?);
        Ok(())
    };
    let browser = async {
        let (url, code) = prompt.await.map_err(|_| Error::Cancelled)?;
        if matches!(flow, Flow::Device) {
            assert_eq!(url, "https://auth.kimi.com/device?user_code=TEST-1234");
            assert_eq!(code, "TEST-1234");
            return Ok::<_, Error>(());
        }
        assert!(code.is_empty());
        assert!(url.starts_with("https://auth.openai.com/oauth/authorize?"));
        let url = Url::parse(&url).map_err(|_| Error::Invalid)?;
        let params: std::collections::HashMap<_, _> = url.query_pairs().into_owned().collect();
        assert_eq!(params["code_challenge_method"], "S256");
        let path = format!("/auth/callback?code=fixture-code&state={}", params["state"]);
        let address = ISSUER.with(|issuer| issuer.callback);
        assert_eq!(
            params["redirect_uri"],
            format!("http://{address}/auth/callback")
        );
        if manual {
            let input = format!("http://{address}{path}");
            let frame = format!("{}\n", serde_json::json!({"op":"callback","input":input}));
            post.send(read_callback(frame.as_bytes()))
                .map_err(|_| Error::Cancelled)?;
        } else {
            let mut socket = TcpStream::connect(address).await?;
            let request = format!("GET {path} HTTP/1.1\r\nHost: {address}\r\n\r\n");
            socket.write_all(request.as_bytes()).await?;
            let mut response = String::new();
            socket.read_to_string(&mut response).await?;
            assert!(response.starts_with("HTTP/1.1 200"));
            public_only(&response);
            assert!(!response.contains(&params["state"]));
        }
        Ok(())
    };
    // A failed bind or early cancellation produces no browser prompt.
    let result = tokio::try_join!(
        host.execute(request.op, cancel, &emit, manual.then_some(callback)),
        browser,
    )
    .map(|(snapshot, ())| snapshot);
    match &result {
        Ok(snapshot) => public_only(&serde_json::to_string(snapshot)?),
        Err(error) => public_only(&serde_json::to_string(&error.event())?),
    }
    result
}

async fn sign_out(host: &Host, account: &Account) -> Result<()> {
    let result = host
        .execute(
            Operation::SignOut {
                revision: host.load()?.revision,
                id: account.provider.id.clone(),
            },
            &CancellationToken::new(),
            &|_| Ok(()),
            None,
        )
        .await?;
    assert!(!result.providers[0].ready);
    assert!(!result.providers[0].has_key);
    assert!(matches!(host.read_secret(account), Err(Error::NeedsKey)));
    Ok(())
}

async fn saved(host: &Host, flow: Flow, listener: &TcpListener) -> Result<Account> {
    let issuer = async {
        let (kind, route) = match flow {
            Flow::Auto | Flow::Paste => ("openai-codex", "GET /models?client_version="),
            Flow::Device => {
                let (socket, _) = receive(listener, "POST /device ", false).await?;
                reply(socket, DEVICE).await?;
                ("kimi-code", "GET /models ")
            },
        };
        grant(listener, kind).await?;
        let (socket, _) = receive(listener, route, true).await?;
        reply(socket, MODELS).await
    };
    let cancel = CancellationToken::new();
    let (snapshot, ()) = tokio::try_join!(login(host, flow, &cancel), async {
        issuer.await.map_err(Error::from)
    })?;
    let provider = &snapshot.providers[0];
    assert!(provider.ready && provider.has_key);
    assert!(provider.models.iter().any(|m| m.id == "fixture-model"));
    assert!(provider.endpoint.starts_with("https://"));
    public_only(&std::fs::read_to_string(host.dir.join("settings.json"))?);
    let account = host.load()?.account(&provider.id)?.clone();
    let access = host.endpoint(&account, snapshot.revision, &cancel).await?;
    assert!(
        access
            .key
            .is_some_and(|key| key.expose_secret() == "fixture-secret")
    );
    Ok(account)
}

#[tokio::test]
async fn cancellation_before_the_prompt_releases_the_fixture_browser() -> anyhow::Result<()> {
    fixture("simple", |host, _| async move {
        let cancel = CancellationToken::new();
        cancel.cancel();
        assert!(matches!(
            login(&host, Flow::Auto, &cancel).await,
            Err(Error::Cancelled)
        ));
        Ok(())
    })
    .await
}

#[tokio::test]
async fn automatic_codex_then_cancel_during_exchange_sign_out_and_recover_by_paste()
-> anyhow::Result<()> {
    fixture("simple", |host, listener| async move {
        let old = saved(&host, Flow::Auto, &listener).await?;
        let cancel = CancellationToken::new();
        let stall = async {
            let (_socket, _) = receive(&listener, "POST /token ", false).await?;
            cancel.cancel();
            Ok::<_, io::Error>(())
        };
        let (cancelled, received) = tokio::join!(login(&host, Flow::Paste, &cancel), stall);
        received?;
        assert!(matches!(
            cancelled,
            Err(Error::Setup(moonkit_provider_setup::Error::Cancelled) | Error::Cancelled)
        ));
        assert!(host.read_secret(&old).is_ok());
        sign_out(&host, &old).await?;
        let fresh = saved(&host, Flow::Paste, &listener).await?;
        assert_eq!(old.provider.id, fresh.provider.id);
        assert_ne!(old.slot, fresh.slot);
        assert_ne!(
            old.provider.models[0].choice,
            fresh.provider.models[0].choice
        );
        Ok(())
    })
    .await
}

#[tokio::test]
async fn kimi_device_sign_out_while_polling_rejects_late_grant_and_can_recover()
-> anyhow::Result<()> {
    fixture("sheprd", |host, listener| async move {
        let old = saved(&host, Flow::Device, &listener).await?;
        let revoke = async {
            let (socket, _) = receive(&listener, "POST /device ", false).await?;
            reply(socket, DEVICE).await?;
            let (socket, _) = receive(&listener, "POST /token ", false).await?;
            sign_out(&host, &old).await?;
            reply(socket, TOKEN).await?;
            Ok::<_, Error>(())
        };
        let cancel = CancellationToken::new();
        let (late, revoked) = tokio::join!(login(&host, Flow::Device, &cancel), revoke);
        revoked?;
        assert!(matches!(late, Err(Error::Stale)));
        assert!(!host.load()?.accounts[0].provider.ready);
        assert!(matches!(host.read_secret(&old), Err(Error::NeedsKey)));
        let fresh = saved(&host, Flow::Device, &listener).await?;
        assert_ne!(old.slot, fresh.slot);
        Ok(())
    })
    .await
}

#[tokio::test]
async fn a_warm_worker_refreshes_the_current_grant_then_observes_sign_out() -> anyhow::Result<()> {
    fixture("simple", |host, listener| {
        crate::providers::with_session(async move {
            let account = saved(&host, Flow::Paste, &listener).await?;
            let revision = host.load()?.revision;
            let cancel = CancellationToken::new();
            // Expire the file slot, leaving the cached public policy unchanged.
            let mut expired: serde_json::Value =
                serde_json::from_str(host.read_secret(&account)?.expose_secret())?;
            expired["expires_at"] = 1.into();
            host.save_secret(&account, Some(&expired.to_string().into()))?;
            let refresh = async {
                let (socket, body) = receive(&listener, "POST /token ", false).await?;
                let params: std::collections::HashMap<_, _> =
                    url::form_urlencoded::parse(&body).into_owned().collect();
                assert_eq!(params["grant_type"], "refresh_token");
                assert_eq!(params["refresh_token"], "fixture-rotation");
                reply(socket, &TOKEN.replace("fixture-secret", "renewed")).await
            };
            let (access, served) =
                tokio::join!(host.endpoint(&account, revision, &cancel), refresh);
            served?;
            assert!(access?.key.is_some_and(|k| k.expose_secret() == "renewed"));
            let next = host.endpoint(&account, revision, &cancel).await?;
            assert!(next.key.is_some_and(|k| k.expose_secret() == "renewed"));
            sign_out(&host, &account).await?;
            assert!(matches!(
                host.endpoint(&account, revision, &cancel).await,
                Err(Error::Stale)
            ));
            Ok(())
        })
    })
    .await
}
