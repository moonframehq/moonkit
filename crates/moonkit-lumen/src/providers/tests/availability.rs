//! All requests stay on loopback and the disposable host uses file credentials.
use {
    super::*,
    crate::protocol::{ModelStatus, Tuning},
    tokio::{net::TcpStream, time::timeout},
};

const FAILED: &str = r#"{"error":{"message":"private diagnostic"}}"#;

fn detect(snapshot: &Snapshot, model: Option<&str>) -> Operation {
    Operation::Detect {
        revision: snapshot.revision,
        id: snapshot.providers[0].id.clone(),
        billable: true,
        model: model.map(str::to_owned),
    }
}

#[tokio::test]
async fn discovery_and_inconclusive_checks_preserve_denial_until_a_successful_retest()
-> anyhow::Result<()> {
    let home = TempDir::new()?;
    let host = host(&home, "simple");
    let (url, server) = mock(vec![
        ("GET /v1/models", 200, MODELS, false),
        ("POST /v1/chat/completions", 403, FAILED, false),
        ("GET /v1/models", 200, MODELS, false),
        ("POST /v1/chat/completions", 503, FAILED, false),
        ("POST /v1/chat/completions", 200, PROBE, false),
        ("POST /v1/chat/completions", 404, FAILED, false),
        ("POST /v1/chat/completions", 200, PROBE, false),
    ])
    .await?;
    let saved = send(&host, Operation::Save {
        revision: 0,
        draft: draft(&url),
    })
    .await?;
    let choice = saved.providers[0].models[0].choice.clone();
    let rejected = send(&host, detect(&saved, Some("first"))).await?;
    let model = &rejected.providers[0].models[0];
    assert_eq!(model.status, ModelStatus::Unsupported);
    assert_eq!(
        model.reason.as_deref(),
        Some("The account cannot access this model")
    );
    assert!(!serde_json::to_string(&rejected)?.contains("private diagnostic"));
    let listed = send(&host, Operation::Refresh {
        revision: rejected.revision,
        id: rejected.providers[0].id.clone(),
    })
    .await?;
    let failed = send(&host, detect(&listed, Some("first"))).await?;
    assert_eq!(failed.providers[0].models[0], *model);
    let mut reloaded = host.load()?;
    reloaded.expire_limits(u64::MAX);
    assert!(matches!(
        reloaded.resolve(Some(&choice)),
        Err(Error::Missing)
    ));
    let restored = send(&host, detect(&failed, Some("first"))).await?;
    assert_eq!(
        restored.providers[0].models[0].status,
        ModelStatus::Supported
    );
    assert!(restored.providers[0].models[0].reason.is_none());
    let missing = send(&host, detect(&restored, Some("first"))).await?;
    assert_eq!(
        missing.providers[0].models[0].reason.as_deref(),
        Some("Unknown model")
    );
    let changed = send(&host, Operation::Tune {
        revision: missing.revision,
        choice: choice.clone(),
        tuning: Tuning {
            strict_tools: Some(true),
            ..Default::default()
        },
    })
    .await?;
    let model = &changed.providers[0].models[0];
    assert_eq!(model.status, ModelStatus::Untested);
    assert!(model.reason.is_none());
    assert_eq!(model.choice, choice);
    let checked = send(&host, detect(&changed, Some("first"))).await?;
    assert_eq!(
        checked.providers[0].models[0].status,
        ModelStatus::Supported
    );
    server.await??;
    Ok(())
}

#[tokio::test]
async fn limited_batch_expires_without_claiming_skipped_models_or_retesting_them()
-> anyhow::Result<()> {
    let home = TempDir::new()?;
    let host = host(&home, "simple");
    let (url, server) = mock(vec![
        ("GET /v1/models", 200, MODELS, false),
        ("POST /v1/chat/completions", 429, FAILED, false),
    ])
    .await?;
    let saved = send(&host, Operation::Save {
        revision: 0,
        draft: draft(&url),
    })
    .await?;
    let events = RefCell::new(Vec::new());
    let limited = host
        .execute(
            detect(&saved, None),
            &CancellationToken::new(),
            &|event| {
                if let Event::Progress { message } = event {
                    events.borrow_mut().push(message);
                }
                Ok(())
            },
            None,
        )
        .await?;
    server.await??;
    let models = &limited.providers[0].models;
    assert_eq!(models[0].status, ModelStatus::Limited);
    assert!(models[0].reason.is_some());
    assert_eq!(models[1], saved.providers[0].models[1]);
    let messages = events.borrow().join(" ");
    assert!(messages.contains("1 of 2"));
    assert!(!messages.contains("2 of 2"));
    assert!(!messages.contains("private diagnostic"));
    let mut state = host.load()?;
    assert_eq!(state.snapshot("simple"), limited);
    state.expire_limits(u64::MAX);
    let expired = state.snapshot("simple");
    assert_eq!(expired.providers[0].models, saved.providers[0].models);
    assert_eq!(expired.revision, limited.revision);
    assert!(matches!(
        send(&host, detect(&limited, None)).await,
        Err(Error::Limited(_))
    ));
    Ok(())
}

async fn respond(mut socket: TcpStream, status: u16, body: &str) -> io::Result<()> {
    let reply = format!(
        "HTTP/1.1 {status} Fixture\r\nConnection: close\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{body}",
        body.len()
    );
    socket.write_all(reply.as_bytes()).await
}

async fn create(host: &Host, listener: &TcpListener) -> anyhow::Result<String> {
    let url = format!("http://{}/v1", listener.local_addr()?);
    let save = send(host, Operation::Save {
        revision: host.load()?.revision,
        draft: draft(&url),
    });
    let catalog = async {
        let (socket, _) = receive(listener, "GET /v1/models", false).await?;
        respond(socket, 200, MODELS).await
    };
    let (saved, listed) = timeout(Duration::from_secs(10), async {
        tokio::join!(save, catalog)
    })
    .await?;
    listed?;
    Ok(saved?.providers.last().ok_or(Error::Missing)?.id.clone())
}

#[cfg(unix)]
#[tokio::test]
async fn independent_helper_processes_merge_results_but_reject_new_stale_requests()
-> anyhow::Result<()> {
    use tokio::process::Command;

    const ROOT: &str = "SHEPRD_TEST_PROBE_HOME";
    const ID: &str = "SHEPRD_TEST_PROBE_ID";
    const REV: &str = "SHEPRD_TEST_PROBE_REV";
    if let Some(dir) = std::env::var_os(ROOT) {
        let host = Host {
            profile: "simple".into(),
            dir: dir.into(),
            store: Store::File,
        };
        let result = send(&host, Operation::Detect {
            revision: std::env::var(REV)?.parse()?,
            id: std::env::var(ID)?,
            billable: true,
            model: None,
        })
        .await?;
        assert_eq!(result.profile, "simple");
        return Ok(());
    }
    let root = TempDir::new()?;
    let host = host(&root, "simple");
    let a = TcpListener::bind("127.0.0.1:0").await?;
    let b = TcpListener::bind("127.0.0.1:0").await?;
    let first = create(&host, &a).await?;
    let second = create(&host, &b).await?;
    let saved = host.load()?.snapshot("simple");
    let binary = test_binary()?;
    let launch = |id: &str| {
        Command::from(crate::platform::command(&binary))
            .args(["--exact","providers::tests::availability::independent_helper_processes_merge_results_but_reject_new_stale_requests"])
            .env(ROOT,&host.dir).env(ID,id).env(REV,saved.revision.to_string())
            .kill_on_drop(true).spawn()
    };
    let mut early = launch(&first)?;
    let mut late = launch(&second)?;
    timeout(Duration::from_secs(15), async {
        let (left, _) = receive(&a, "POST /v1/chat/completions", false).await?;
        let (right, _) = receive(&b, "POST /v1/chat/completions", false).await?;
        assert!(matches!(
            send(&host, detect(&saved, None)).await,
            Err(Error::Busy)
        ));
        respond(left, 403, FAILED).await?;
        let (next, _) = receive(&a, "POST /v1/chat/completions", false).await?;
        respond(next, 200, PROBE).await?;
        assert!(early.wait().await?.success());
        assert!(matches!(
            send(&host, detect(&saved, None)).await,
            Err(Error::Stale)
        ));
        // The second billable request on B starts after A's commit. Its
        // original consent is still valid because no settings edit occurred.
        respond(right, 200, PROBE).await?;
        let (next, _) = receive(&b, "POST /v1/chat/completions", false).await?;
        respond(next, 404, FAILED).await?;
        assert!(late.wait().await?.success());
        Ok::<_, anyhow::Error>(())
    })
    .await??;
    let result = host.load()?.snapshot("simple");
    assert_eq!(result.revision, saved.revision + 2);
    assert_eq!(
        result.providers[0].models[0].status,
        ModelStatus::Unsupported
    );
    assert_eq!(result.providers[0].models[1].status, ModelStatus::Supported);
    assert_eq!(result.providers[1].models[0].status, ModelStatus::Supported);
    assert_eq!(
        result.providers[1].models[1].status,
        ModelStatus::Unsupported
    );
    Ok(())
}

#[tokio::test]
async fn a_configuration_edit_ends_a_run_of_mergeable_probe_revisions() -> anyhow::Result<()> {
    let home = TempDir::new()?;
    let host = host(&home, "simple");
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let id = create(&host, &listener).await?;
    let saved = host.load()?.snapshot("simple");
    let probe = send(&host, detect(&saved, Some("first")));
    let check = async {
        let (socket, _) = receive(&listener, "POST /v1/chat/completions", false).await?;
        respond(socket, 200, PROBE).await
    };
    let (result, acknowledged) = timeout(Duration::from_secs(10), async {
        tokio::join!(probe, check)
    })
    .await?;
    acknowledged?;
    let tested = result?;
    let second = send(&host, detect(&tested, None));
    let disable = async {
        let (socket, _) = receive(&listener, "POST /v1/chat/completions", false).await?;
        let snapshot = send(&host, Operation::Enable {
            revision: tested.revision,
            id,
            enabled: false,
        })
        .await?;
        respond(socket, 403, FAILED).await?;
        Ok::<_, Error>(snapshot)
    };
    let (late, changed) = timeout(Duration::from_secs(10), async {
        tokio::join!(second, disable)
    })
    .await?;
    assert!(matches!(late, Err(Error::Stale)));
    assert_eq!(host.load()?.snapshot("simple"), changed?);
    assert!(matches!(listener.into_std()?.accept(),Err(e) if e.kind()==io::ErrorKind::WouldBlock));
    Ok(())
}

#[tokio::test]
async fn old_helper_rate_limit_expires_without_writing_to_the_profile() -> anyhow::Result<()> {
    let home = TempDir::new()?;
    let host = host(&home, "simple");
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let id = create(&host, &listener).await?;
    let mut old = host.load()?;
    old.accounts[0].provider.models[0].status = ModelStatus::Limited;
    let bytes = serde_json::to_vec(&old)?;
    assert!(!String::from_utf8_lossy(&bytes).contains("availability"));
    let path = host.dir.join("settings.json");
    std::fs::write(&path, &bytes)?;
    let backoff = host.dir.join(format!("probe-{id}.json"));
    crate::private_file::prepare(&backoff)?;
    for (until, expected) in [(u64::MAX, ModelStatus::Limited), (1, ModelStatus::Untested)] {
        std::fs::write(
            &backoff,
            serde_json::to_vec(&serde_json::json!({"until_ms":until,"delay_ms":1000}))?,
        )?;
        assert_eq!(host.load()?.accounts[0].provider.models[0].status, expected);
        assert_eq!(
            host.current()?.accounts[0].provider.models[0].status,
            expected
        );
    }
    assert_eq!(std::fs::read(&path)?, bytes);
    Ok(())
}
