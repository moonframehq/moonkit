mod auxiliary;
mod availability;
#[cfg(unix)]
mod lifecycle;
mod routing;
mod worker;

use {
    super::*,
    crate::{
        protocol::{Draft, ModelStatus, Provider},
        providers::credentials::Store,
    },
    std::cell::RefCell,
    tempfile::TempDir,
    tokio::{
        io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader},
        net::TcpListener,
    },
};

const MODELS: &str = r#"{"data":[{"id":"first"},{"id":"second"}]}"#;
const PROBE: &str = r#"{"choices":[{"message":{"content":"ok"}}]}"#;

#[cfg(unix)]
pub(super) fn test_binary() -> io::Result<std::path::PathBuf> {
    // Re-exec the running inode on Linux. Copying it for each test can
    // leave a writable descriptor in a concurrent fork and fail with ETXTBSY.
    if cfg!(target_os = "linux") {
        Ok("/proc/self/exe".into())
    } else {
        std::env::current_exe()
    }
}

fn host(root: &TempDir, profile: &str) -> Host {
    Host {
        profile: profile.into(),
        dir: root.path().join(profile),
        store: Store::File,
    }
}

fn draft(url: &str) -> Draft {
    Draft {
        alias: "Fixture".into(),
        kind: "custom".into(),
        endpoint: url.into(),
        ..Draft::default()
    }
}

async fn send(host: &Host, op: Operation) -> Result<Snapshot> {
    tokio::time::timeout(
        Duration::from_secs(5),
        host.execute(op, &CancellationToken::new(), &|_| Ok(()), None),
    )
    .await
    .map_err(|_| Error::Timeout)?
}

pub(super) async fn receive(
    listener: &TcpListener,
    route: &str,
    auth: bool,
) -> io::Result<(tokio::net::TcpStream, Vec<u8>)> {
    let (socket, _) = listener.accept().await?;
    let mut reader = BufReader::new(socket);
    let mut line = String::new();
    reader.read_line(&mut line).await?;
    assert!(line.starts_with(route));
    let mut authorized = false;
    let mut size = 0;
    loop {
        line.clear();
        if reader.read_line(&mut line).await? == 0 || line == "\r\n" {
            break;
        }
        let line = line.to_ascii_lowercase();
        if line.starts_with("authorization:") {
            assert_eq!(line.trim(), "authorization: bearer fixture-secret");
            authorized = true;
        }
        if let Some(length) = line.strip_prefix("content-length: ") {
            size = length.trim().parse::<usize>().map_err(io::Error::other)?;
        }
    }
    assert_eq!(auth, authorized);
    let mut payload = vec![0; size];
    reader.read_exact(&mut payload).await?;
    Ok((reader.into_inner(), payload))
}

/// Serve a finite sequence on loopback. Check both the route and whether
/// the request sends a credential. The fixture never touches the keyring.
async fn mock(
    replies: Vec<(&'static str, u16, &'static str, bool)>,
) -> io::Result<(String, tokio::task::JoinHandle<io::Result<()>>)> {
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let url = format!("http://{}/v1", listener.local_addr()?);
    let handler = tokio::spawn(async move {
        for (route, status, body, auth) in replies {
            let (mut socket, payload) = receive(&listener, route, auth).await?;
            if route.starts_with("POST") {
                let json: serde_json::Value = serde_json::from_slice(&payload)?;
                assert_eq!(json["stream"], false);
                assert_eq!(json["max_tokens"], 1);
                assert_eq!(json["model"], "first");
            }
            let backoff = if status == 429 {
                "Retry-After: 120\r\n"
            } else {
                ""
            };
            let reply = format!(
                "HTTP/1.1 {status} Fixture\r\n{backoff}Connection: close\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{body}",
                body.len()
            );
            socket.write_all(reply.as_bytes()).await?;
        }
        Ok(())
    });
    Ok((url, handler))
}

#[test]
fn pipe_bounds_and_profile_names() {
    assert!(matches!(Host::new("../other"), Err(Error::Invalid)));
    assert!(matches!(
        read_request(&b"{\"version\":2,\"profile\":\"simple\",\"op\":\"snapshot\"}\n"[..]),
        Err(Error::Protocol)
    ));
    assert!(matches!(
        read_request(&vec![0; REQUEST_LIMIT + 1][..]),
        Err(Error::TooLarge)
    ));
    assert!(matches!(read_request(&b"{}"[..]), Err(Error::Protocol)));
}

#[tokio::test]
async fn preview_does_not_commit_and_real_detection_requires_consent() -> anyhow::Result<()> {
    let root = TempDir::new()?;
    let host = host(&root, "simple");
    let (url, server) = mock(vec![
        ("GET /v1/models", 200, MODELS, false),
        ("GET /v1/models", 200, MODELS, false),
        ("POST /v1/chat/completions", 200, PROBE, false),
        ("POST /v1/chat/completions", 429, "{}", false),
    ])
    .await?;
    let preview = send(&host, Operation::Test {
        revision: 0,
        draft: draft(&url),
    })
    .await?;
    assert!(preview.default_choice.is_some());
    assert!(host.load()?.accounts.is_empty());
    let saved = send(&host, Operation::Save {
        revision: 0,
        draft: draft(&url),
    })
    .await?;
    let p = &saved.providers[0];
    assert_eq!(p.models[0].status, ModelStatus::Untested);
    let op = |billable| Operation::Detect {
        revision: saved.revision,
        id: p.id.clone(),
        billable,
        model: Some("first".into()),
    };
    assert!(matches!(
        send(&host, op(false)).await,
        Err(Error::NeedsConsent)
    ));
    let events = RefCell::new(vec![]);
    let probed = host
        .execute(
            op(true),
            &CancellationToken::new(),
            &|e| {
                events.borrow_mut().push(e);
                Ok(())
            },
            None,
        )
        .await?;
    assert!(
        events
            .borrow()
            .iter()
            .any(|e| matches!(e,Event::Progress{message} if message.contains("1 of 1")))
    );
    assert_eq!(probed.providers[0].models[0].status, ModelStatus::Supported);
    let limited = send(&host, Operation::Detect {
        revision: probed.revision,
        id: p.id.clone(),
        billable: true,
        model: Some("first".into()),
    })
    .await?;
    assert_eq!(limited.providers[0].models[0].status, ModelStatus::Limited);
    assert_eq!(limited.providers[0].models[1].status, ModelStatus::Untested);
    server.await??;
    let restarted = host.clone();
    let result = send(&restarted, Operation::Detect {
        revision: limited.revision,
        id: p.id.clone(),
        billable: true,
        model: Some("second".into()),
    })
    .await;
    assert!(matches!(result,Err(Error::Limited(seconds)) if seconds>100 && seconds<=120));
    assert_eq!(restarted.load()?.revision, limited.revision);
    Ok(())
}

#[cfg(unix)]
#[tokio::test]
async fn credentials_are_scoped_and_failed_edit_keeps_working_configuration() -> anyhow::Result<()>
{
    let root = TempDir::new()?;
    let sheprd = host(&root, "sheprd");
    let simple = host(&root, "simple");
    let (url, server) = mock(vec![
        ("GET /v1/models", 200, MODELS, true),
        ("GET /v1/models", 401, "fixture-secret", true),
        ("GET /v1/models", 200, MODELS, true),
    ])
    .await?;
    let mut draft = draft(&url);
    draft.key = Some("fixture-secret".into());
    let saved = send(&sheprd, Operation::Save {
        revision: 0,
        draft: draft.clone(),
    })
    .await?;
    let provider = &saved.providers[0];
    assert!(provider.has_key);
    assert!(!serde_json::to_string(&saved)?.contains("fixture-secret"));
    assert!(!std::fs::read_to_string(sheprd.dir.join("settings.json"))?.contains("fixture-secret"));
    assert!(simple.load()?.accounts.is_empty());
    assert!(matches!(
        resolve_on(simple, saved.default_choice.as_deref()).await,
        Err(Error::Missing)
    ));
    let old = sheprd.load()?;
    let account = old.account(&provider.id)?;
    let mut wrong = sheprd.clone();
    wrong.profile = "simple".into();
    assert!(matches!(wrong.read_secret(account), Err(Error::NeedsKey)));
    let mut changed = account.clone();
    changed.provider.endpoint.push_str("/other");
    assert!(matches!(sheprd.read_secret(&changed), Err(Error::NeedsKey)));
    draft.id = Some(provider.id.clone());
    draft.key = None;
    draft.endpoint.push_str("/other");
    assert!(matches!(
        send(&sheprd, Operation::Save {
            revision: saved.revision,
            draft: draft.clone()
        })
        .await,
        Err(Error::NeedsKey)
    ));
    draft.endpoint = url;
    draft.alias = "Failed".into();
    let failed = send(&sheprd, Operation::Save {
        revision: saved.revision,
        draft,
    })
    .await;
    assert!(matches!(failed, Err(Error::Discovery(_))));
    assert_eq!(sheprd.load()?.snapshot("sheprd"), saved);
    let refreshed = send(&sheprd, Operation::Refresh {
        revision: saved.revision,
        id: provider.id.clone(),
    })
    .await?;
    assert_eq!(refreshed.default_choice, saved.default_choice);
    let resolved = resolve_on(sheprd.clone(), None).await?;
    assert_eq!(resolved.provider.name(), provider.id);
    assert_eq!(resolved.provider.id(), "first");
    let signed_out = send(&sheprd, Operation::SignOut {
        revision: refreshed.revision,
        id: provider.id.clone(),
    })
    .await?;
    assert!(signed_out.default_choice.is_none());
    assert!(matches!(sheprd.read_secret(account), Err(Error::NeedsKey)));
    assert!(matches!(
        resolve_on(sheprd, Some(&resolved.choice)).await,
        Err(Error::Missing)
    ));
    server.await??;
    Ok(())
}

#[tokio::test]
async fn choices_never_follow_a_changed_endpoint_or_default() -> anyhow::Result<()> {
    let root = TempDir::new()?;
    let host = host(&root, "sheprd");
    let (a, first) = mock(vec![("GET /v1/models", 200, MODELS, false)]).await?;
    let (b, second) = mock(vec![
        ("GET /v1/models", 200, MODELS, false),
        ("GET /v1/models", 200, MODELS, false),
    ])
    .await?;
    let one = send(&host, Operation::Save {
        revision: 0,
        draft: draft(&a),
    })
    .await?;
    let two = send(&host, Operation::Save {
        revision: one.revision,
        draft: draft(&b),
    })
    .await?;
    let choice = |p: &Provider| p.models[0].choice.clone();
    let old = choice(&two.providers[0]);
    let other = choice(&two.providers[1]);
    assert_ne!(old, other);
    let selected = send(&host, Operation::Select {
        revision: two.revision,
        choice: other.clone(),
    })
    .await?;
    let model = send(&host, Operation::Model {
        revision: selected.revision,
        choice: other.clone(),
        enabled: true,
        favorite: true,
        reasoning: Some(moonkit_llm::ReasoningEffort::High),
    })
    .await?;
    let resolved = resolve_on(host.clone(), None).await?;
    assert_eq!(resolved.choice, other);
    assert_eq!(resolved.model, "first");
    assert_eq!(resolved.reasoning, Some(moonkit_llm::ReasoningEffort::High));
    assert_eq!(resolve_on(host.clone(), Some(&old)).await?.choice, old);
    let mut update = draft(&b);
    update.id = Some(one.providers[0].id.clone());
    let moved = send(&host, Operation::Save {
        revision: model.revision,
        draft: update,
    })
    .await?;
    assert!(matches!(
        resolve_on(host.clone(), Some(&old)).await,
        Err(Error::Missing)
    ));
    let disabled = send(&host, Operation::Enable {
        revision: moved.revision,
        id: two.providers[1].id.clone(),
        enabled: false,
    })
    .await?;
    assert_ne!(disabled.default_choice, Some(other.clone()));
    assert!(matches!(
        resolve_on(host, Some(&other)).await,
        Err(Error::Missing)
    ));
    first.await??;
    second.await??;
    Ok(())
}

#[tokio::test]
async fn concurrent_change_and_cancellation_discard_late_results() -> anyhow::Result<()> {
    let root = TempDir::new()?;
    let host = host(&root, "sheprd");
    let (url, server) = mock(vec![("GET /v1/models", 200, MODELS, false)]).await?;
    let stale = host.load()?;
    let saved = send(&host, Operation::Save {
        revision: 0,
        draft: draft(&url),
    })
    .await?;
    let cancel = CancellationToken::new();
    assert!(matches!(
        host.commit(stale, None, &cancel).await,
        Err(Error::Stale)
    ));
    let mut state = host.load()?;
    state.accounts.clear();
    cancel.cancel();
    assert!(matches!(
        host.commit(state, None, &cancel).await,
        Err(Error::Cancelled)
    ));
    assert_eq!(host.load()?.snapshot("sheprd"), saved);
    server.await??;
    Ok(())
}

#[tokio::test]
async fn refuse_untrusted_oauth_and_credential_echo() -> anyhow::Result<()> {
    let root = TempDir::new()?;
    let host = host(&root, "simple");
    let mut oauth = draft("https://untrusted.invalid");
    oauth.kind = "github-copilot".into();
    assert!(matches!(
        send(&host, Operation::Oauth {
            revision: 0,
            draft: oauth
        })
        .await,
        Err(Error::Invalid)
    ));
    let (url, server) = mock(vec![(
        "GET /v1/models",
        200,
        r#"{"data":[{"id":"fixture-secret"}]}"#,
        true,
    )])
    .await?;
    let mut draft = draft(&url);
    draft.key = Some("fixture-secret".into());
    assert!(matches!(
        send(&host, Operation::Test { revision: 0, draft }).await,
        Err(Error::Invalid)
    ));
    server.await??;
    Ok(())
}

#[tokio::test]
async fn manual_models_and_tuning_survive_restart() -> anyhow::Result<()> {
    use crate::protocol::Tuning;
    let root = TempDir::new()?;
    let store = host(&root, "simple");
    let (url, server) = mock(vec![("GET /v1/models", 404, "{}", false)]).await?;
    let mut draft = draft(&url);
    draft.models = vec!["manual".into(), " manual ".into()];
    let saved = send(&store, Operation::Save { revision: 0, draft }).await?;
    assert_eq!(saved.providers[0].manual, ["manual"]);
    let choice = saved.default_choice.ok_or(Error::Missing)?;
    let op = |window| Operation::Tune {
        revision: saved.revision,
        choice: choice.clone(),
        tuning: Tuning {
            context_window: Some(window),
            tool_mode: Some(moonkit_llm::ToolMode::Off),
            strict_tools: Some(false),
            cache_retention: Some(moonkit_llm::CacheRetention::Short),
            wire_api: Some(moonkit_llm::WireApi::Responses),
            ..Tuning::default()
        },
    };
    assert!(matches!(send(&store, op(0)).await, Err(Error::Invalid)));
    let tuned = send(&store, op(32000)).await?;
    let restarted = host(&root, "simple");
    let resolved = resolve_on(restarted.clone(), Some(&choice)).await?;
    assert_eq!(resolved.provider.context_window(), 32000);
    assert!(!resolved.provider.supports_tools());
    let removed = send(&restarted, Operation::Remove {
        revision: tuned.revision,
        id: tuned.providers[0].id.clone(),
    })
    .await?;
    assert!(removed.providers.is_empty());
    assert!(removed.default_choice.is_none());
    server.await??;
    Ok(())
}

#[tokio::test]
async fn codex_grant_cannot_be_used_for_another_oauth_account_type() -> anyhow::Result<()> {
    use {super::settings::Account, moonkit_provider_setup::OAuthTokens, secrecy::SecretString};

    let tokens = OAuthTokens::import_codex(
        r#"{"tokens":{"account_id":"example","access_token":"fixture-only"}}"#,
    )?;
    let secret = SecretString::from(tokens.encode_secret()?);
    let oauth = |kind: &str| {
        Account::draft(
            Draft {
                kind: kind.into(),
                alias: "Fixture".into(),
                ..Draft::default()
            },
            None,
            true,
            false,
        )
    };
    let account = oauth("openai-codex")?;
    let _access = account.connect(Some(&secret))?;
    let wrong = oauth("kimi-code")?;
    assert!(matches!(
        wrong.connect(Some(&secret)),
        Err(Error::Setup(
            moonkit_provider_setup::Error::WrongDestination
        ))
    ));
    assert!(matches!(account.connect(None), Err(Error::NeedsKey)));
    assert!(matches!(oauth("custom"), Err(Error::Invalid)));
    Ok(())
}

#[tokio::test]
async fn cancellation_interrupts_discovery_before_saving() -> anyhow::Result<()> {
    let root = TempDir::new()?;
    let host = host(&root, "sheprd");
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let url = format!("http://{}/v1", listener.local_addr()?);
    let cancel = CancellationToken::new();
    let op = Operation::Save {
        revision: 0,
        draft: draft(&url),
    };
    let stop = async {
        let (_socket, _) = listener.accept().await?;
        cancel.cancel();
        Ok::<_, io::Error>(())
    };
    let (outcome, stopped) = tokio::time::timeout(Duration::from_secs(5), async {
        tokio::join!(host.execute(op, &cancel, &|_| Ok(()), None), stop)
    })
    .await?;
    stopped?;
    assert!(matches!(outcome, Err(Error::Cancelled)));
    assert!(host.load()?.accounts.is_empty());
    Ok(())
}

#[tokio::test]
async fn resolved_provider_streams_with_tools_before_response_finishes() -> anyhow::Result<()> {
    use {
        moonkit_llm::{ChatMessage, StreamEvent},
        std::future::poll_fn,
    };

    let root = TempDir::new()?;
    let host = host(&root, "sheprd");
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let url = format!("http://{}/v1", listener.local_addr()?);
    let (release, observed) = tokio::sync::oneshot::channel();
    let server = tokio::spawn(async move {
        let (mut socket, _) = receive(&listener, "GET /v1/models", false).await?;
        let reply = format!(
            "HTTP/1.1 200 OK\r\nConnection: close\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{MODELS}",
            MODELS.len()
        );
        socket.write_all(reply.as_bytes()).await?;
        drop(socket);
        let (mut socket, payload) = receive(&listener, "POST /v1/chat/completions", false).await?;
        let json: serde_json::Value = serde_json::from_slice(&payload)?;
        assert_eq!(json["stream"], true);
        assert_eq!(json["model"], "first");
        assert_eq!(json["tools"][0]["function"]["name"], "read_fixture");
        socket.write_all(b"HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nConnection: close\r\n\r\ndata: {\"choices\":[{\"index\":0,\"delta\":{\"content\":\"first\"}}]}\n\n").await?;
        observed.await?;
        socket.write_all(b"data: {\"choices\":[{\"index\":0,\"delta\":{\"content\":\" last\"},\"finish_reason\":\"stop\"}]}\n\ndata: [DONE]\n\n").await?;
        Ok::<(), anyhow::Error>(())
    });
    let saved = send(&host, Operation::Save {
        revision: 0,
        draft: draft(&url),
    })
    .await?;
    let model = resolve_on(host, saved.default_choice.as_deref()).await?;
    let tools = vec![
        serde_json::json!({"name":"read_fixture","description":"Read fixture","parameters":{"type":"object","properties":{}}}),
    ];
    let mut events = model
        .provider
        .stream_with_tools(vec![ChatMessage::user("Hello")], tools);
    let mut release = Some(release);
    let mut text = String::new();
    let mut done = false;
    tokio::time::timeout(Duration::from_secs(5), async {
        while let Some(event) = poll_fn(|cx| events.as_mut().poll_next(cx)).await {
            assert!(!done);
            #[allow(
                clippy::wildcard_enum_match_arm,
                reason = "This test only observes text and stream completion"
            )]
            match event {
                StreamEvent::Delta(delta) => {
                    text.push_str(&delta);
                    if let Some(tx) = release.take() {
                        assert_eq!(text, "first");
                        assert!(tx.send(()).is_ok());
                    }
                },
                StreamEvent::Done(_) => done = true,
                StreamEvent::Error(e) => return Err(e),
                _ => {},
            }
        }
        Ok(())
    })
    .await??;
    assert!(done);
    assert_eq!(text, "first last");
    server.await??;
    Ok(())
}

#[test]
fn callback_frames_are_bounded_and_single_purpose() {
    use secrecy::ExposeSecret;
    let line = b"{\"op\":\"callback\",\"input\":\"fixture#state\"}\n";
    assert!(
        matches!(read_callback(&line[..]), Ok(value) if value.expose_secret()=="fixture#state")
    );
    assert!(matches!(
        read_callback(&b"{\"op\":\"cancel\"}\n"[..]),
        Err(Error::Cancelled)
    ));
    assert!(matches!(read_callback(&b""[..]), Err(Error::Cancelled)));
    assert!(matches!(
        read_callback(&b"{\"op\":\"snapshot\"}\n"[..]),
        Err(Error::Protocol)
    ));
    assert!(matches!(
        read_callback(&vec![b'a'; REQUEST_LIMIT + 1][..]),
        Err(Error::TooLarge)
    ));
}

fn manual_op() -> Operation {
    Operation::OauthManual {
        revision: 0,
        draft: Draft {
            alias: "Codex".into(),
            kind: "openai-codex".into(),
            ..Draft::default()
        },
    }
}

#[tokio::test]
async fn pasted_callback_rejects_wrong_state_without_saving_or_leaking_it() -> anyhow::Result<()> {
    let root = TempDir::new()?;
    let host = host(&root, "sheprd");
    let (tx, rx) = tokio::sync::oneshot::channel();
    let tx = RefCell::new(Some(tx));
    let outcome = host
        .execute(
            manual_op(),
            &CancellationToken::new(),
            &|event| {
                let Event::Login {
                    url,
                    code,
                    expires_in,
                } = event
                else {
                    return Err(Error::Protocol);
                };
                assert!(
                    url.starts_with("https://auth.openai.com/oauth/authorize?")
                        && url.contains("code_challenge=")
                );
                assert!(code.is_empty() && expires_in > 0);
                let send = tx.borrow_mut().take().ok_or(Error::Protocol)?;
                assert!(send.send(Ok("fixture-code#wrong-state".into())).is_ok());
                Ok(())
            },
            Some(rx),
        )
        .await;
    assert!(matches!(
        outcome,
        Err(Error::Setup(moonkit_provider_setup::Error::InvalidCallback))
    ));
    let error = outcome.err().ok_or(Error::Protocol)?;
    let wire = serde_json::to_string(&error.event())?;
    assert!(
        !wire.contains("fixture-code") && !wire.contains("wrong-state") && !wire.contains("https:")
    );
    assert!(host.load()?.accounts.is_empty());
    Ok(())
}

#[tokio::test]
async fn stale_or_cancelled_manual_login_never_exchanges_input() -> anyhow::Result<()> {
    let root = TempDir::new()?;
    let host = host(&root, "simple");
    let cancel = CancellationToken::new();
    let (_tx, rx) = tokio::sync::oneshot::channel();
    let outcome = host
        .execute(
            manual_op(),
            &cancel,
            &|_| {
                cancel.cancel();
                Ok(())
            },
            Some(rx),
        )
        .await;
    assert!(matches!(outcome, Err(Error::Cancelled)));
    let cancel = CancellationToken::new();
    let (tx, rx) = tokio::sync::oneshot::channel();
    let (prompt, ready) = tokio::sync::oneshot::channel();
    let prompt = RefCell::new(Some(prompt));
    let issue = |_| {
        if let Some(tx) = prompt.borrow_mut().take() {
            let _ = tx.send(());
        }
        Ok(())
    };
    let change = async {
        ready.await.map_err(|_| Error::Cancelled)?;
        host.commit(host.load()?, None, &cancel).await?;
        assert!(tx.send(Ok("fixture#wrong".into())).is_ok());
        Ok::<_, Error>(())
    };
    let (outcome, changed) =
        tokio::join!(host.execute(manual_op(), &cancel, &issue, Some(rx)), change);
    changed?;
    assert!(matches!(outcome, Err(Error::Stale)));
    Ok(())
}

#[tokio::test]
async fn manual_login_exchanges_one_valid_paste_with_pkce() -> anyhow::Result<()> {
    use moonkit_provider_setup::OAuthClient;
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let mut config = OAuthClient::defaults("openai-codex")?;
    config.token_url = format!("http://{}/token", listener.local_addr()?);
    let redirect = config.redirect_uri.clone();
    let client = OAuthClient::with_config("openai-codex", None, config, Default::default())?;
    let server = tokio::spawn(async move {
        let (mut socket, body) = receive(&listener, "POST /token", false).await?;
        let params = url::form_urlencoded::parse(&body);
        assert!(params.clone().any(|(k, v)| k == "code" && v == "fixture"));
        assert!(
            params
                .clone()
                .any(|(k, v)| k == "code_verifier" && !v.is_empty())
        );
        let body = r#"{"access_token":"test-only","account_id":"fixture","expires_in":1800}"#;
        let reply = format!(
            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len()
        );
        socket.write_all(reply.as_bytes()).await?;
        Ok::<(), anyhow::Error>(())
    });
    let (tx, rx) = tokio::sync::oneshot::channel();
    let cancel = CancellationToken::new();
    let grant = tokio::time::timeout(
        Duration::from_secs(5),
        auth::manual_login(
            &client,
            &cancel,
            |prompt| {
                let url = url::Url::parse(&prompt.url).map_err(|_| Error::Invalid)?;
                let state = url
                    .query_pairs()
                    .find(|(k, _)| k == "state")
                    .ok_or(Error::Protocol)?
                    .1;
                let input = format!("{redirect}?code=fixture&state={state}");
                tx.send(Ok(input.into())).map_err(|_| Error::Cancelled)
            },
            rx,
            || Ok(()),
        ),
    )
    .await??;
    server.await??;
    assert!(grant.access_token() == "test-only");
    Ok(())
}
