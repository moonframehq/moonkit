use {super::*, crate::protocol::ModelStatus, secrecy::ExposeSecret, tokio::time::timeout};

async fn account(host: &Host, url: &str) -> Result<(u64, String)> {
    let mut input = draft(url);
    input.key = Some("fixture-secret".into());
    let saved = send(host, Operation::Save {
        revision: 0,
        draft: input,
    })
    .await?;
    Ok((saved.revision, saved.providers[0].id.clone()))
}

async fn reply(mut socket: tokio::net::TcpStream, body: &str) -> io::Result<()> {
    let reply = format!(
        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nConnection: close\r\nContent-Length: {}\r\n\r\n{body}",
        body.len()
    );
    socket.write_all(reply.as_bytes()).await
}

#[tokio::test]
async fn signout_discards_late_discovery_and_stops_pending_billable_probes() -> anyhow::Result<()> {
    for detect in [false, true] {
        let root = TempDir::new()?;
        let host = host(&root, "simple");
        let listener = TcpListener::bind("127.0.0.1:0").await?;
        let url = format!("http://{}/v1", listener.local_addr()?);
        let setup = async {
            let (socket, _) = receive(&listener, "GET /v1/models", true).await?;
            reply(socket, MODELS).await
        };
        let (created, served) = timeout(Duration::from_secs(10), async {
            tokio::join!(account(&host, &url), setup)
        })
        .await?;
        served?;
        let (revision, id) = created?;
        let saved = host.load()?;
        let old = saved.account(&id)?;
        let operation = if detect {
            Operation::Detect {
                revision,
                id: id.clone(),
                billable: true,
                model: None,
            }
        } else {
            Operation::Refresh {
                revision,
                id: id.clone(),
            }
        };
        let revoke = async {
            let route = if detect {
                "POST /v1/chat/completions"
            } else {
                "GET /v1/models"
            };
            let (socket, _) = receive(&listener, route, true).await?;
            let revoked = send(&host, Operation::SignOut {
                revision,
                id: id.clone(),
            })
            .await?;
            reply(
                socket,
                if detect {
                    PROBE
                } else {
                    r#"{"data":[{"id":"late"}]}"#
                },
            )
            .await?;
            Ok::<_, Error>(revoked)
        };
        let (result, revoked) = timeout(Duration::from_secs(10), async {
            tokio::join!(send(&host, operation), revoke)
        })
        .await?;
        assert!(matches!(result, Err(Error::Stale)));
        let revoked = revoked?;
        assert_eq!(host.load()?.snapshot("simple"), revoked);
        assert!(!revoked.providers[0].ready);
        assert!(matches!(host.read_secret(old), Err(Error::NeedsKey)));
        let listener = listener.into_std()?;
        assert!(matches!(listener.accept(),Err(e) if e.kind()==io::ErrorKind::WouldBlock));
    }
    Ok(())
}

#[tokio::test]
async fn failed_replacement_is_never_stored_and_an_existing_slot_is_not_a_draft()
-> anyhow::Result<()> {
    let root = TempDir::new()?;
    let host = host(&root, "simple");
    let (url, original) = mock(vec![("GET /v1/models", 200, MODELS, true)]).await?;
    let (revision, id) = account(&host, &url).await?;
    original.await??;
    let state = host.load()?;
    let saved = state.snapshot("simple");
    let old = state.account(&id)?.clone();
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let mut edited = draft(&format!("http://{}/v1", listener.local_addr()?));
    edited.id = Some(id.clone());
    edited.key = Some("draft-only".into());
    let reject = async {
        let (socket, _) = listener.accept().await?;
        let mut input = BufReader::new(socket);
        let mut headers = String::new();
        while !headers.ends_with("\r\n\r\n") {
            if input.read_line(&mut headers).await? == 0 {
                return Err(io::ErrorKind::UnexpectedEof.into());
            }
        }
        assert!(
            headers
                .to_lowercase()
                .contains("authorization: bearer draft-only")
        );
        assert!(!headers.contains("fixture-secret"));
        input
            .into_inner()
            .write_all(b"HTTP/1.1 401 Denied\r\nContent-Length: 0\r\nConnection: close\r\n\r\n")
            .await
    };
    let (result, rejected) = timeout(Duration::from_secs(10), async {
        tokio::join!(
            send(&host, Operation::Save {
                revision,
                draft: edited
            }),
            reject
        )
    })
    .await?;
    rejected?;
    assert!(matches!(result, Err(Error::Discovery(_))));
    let duplicate = host
        .commit(
            state,
            Some((id, "draft-only".into())),
            &CancellationToken::new(),
        )
        .await;
    assert!(matches!(duplicate, Err(Error::Invalid)));
    assert_eq!(host.load()?.snapshot("simple"), saved);
    assert!(host.read_secret(&old)?.expose_secret() == "fixture-secret");
    let secrets = std::fs::read_dir(&host.dir)?
        .filter_map(|entry| entry.ok())
        .filter(|e| e.path().extension().is_some_and(|ext| ext == "secret"))
        .count();
    assert_eq!(secrets, 1);
    Ok(())
}

#[tokio::test]
async fn helper_deadline_or_cancellation_while_waiting_for_settings_cannot_commit_later()
-> anyhow::Result<()> {
    let root = TempDir::new()?;
    let host = host(&root, "simple");
    let before = host.load()?;
    let guard = host
        .lock("settings.lock", &CancellationToken::new())
        .await?;
    let cancel = CancellationToken::new();
    let result = timed(
        Duration::from_millis(50),
        &cancel,
        host.commit(before, None, &cancel),
    )
    .await;
    assert!(matches!(result, Err(Error::Timeout)));
    assert!(cancel.is_cancelled());
    let second = CancellationToken::new();
    let stop = async {
        tokio::task::yield_now().await;
        second.cancel();
    };
    let (cancelled, ()) = tokio::join!(host.commit(host.load()?, None, &second), stop);
    assert!(matches!(cancelled, Err(Error::Cancelled)));
    drop(guard);
    let next = host
        .commit(host.load()?, None, &CancellationToken::new())
        .await?;
    assert_eq!(next.revision, 1);
    assert_eq!(host.load()?.revision, 1);
    Ok(())
}

#[tokio::test]
async fn same_revision_edits_have_only_one_winner() -> anyhow::Result<()> {
    let root = TempDir::new()?;
    let owner = host(&root, "sheprd");
    let contender = host(&root, "sheprd");
    let cancel = CancellationToken::new();
    let start = owner.load()?;
    let other = contender.load()?;
    let (a, b) = tokio::join!(
        owner.commit(start, None, &cancel),
        contender.commit(other, None, &cancel)
    );
    assert!(matches!(
        (a, b),
        (Ok(_), Err(Error::Stale)) | (Err(Error::Stale), Ok(_))
    ));
    assert_eq!(owner.load()?.revision, 1);
    assert_eq!(host(&root, "simple").load()?.revision, 0);
    Ok(())
}

#[tokio::test]
async fn moving_an_instance_does_not_transfer_the_previous_endpoint_cooldown() -> anyhow::Result<()>
{
    let root = TempDir::new()?;
    let host = host(&root, "simple");
    let (first, a) = mock(vec![
        ("GET /v1/models", 200, MODELS, false),
        ("POST /v1/chat/completions", 429, "{}", false),
    ])
    .await?;
    let (second, b) = mock(vec![
        ("GET /v1/models", 200, MODELS, false),
        ("POST /v1/chat/completions", 200, PROBE, false),
    ])
    .await?;
    let saved = send(&host, Operation::Save {
        revision: 0,
        draft: draft(&first),
    })
    .await?;
    let id = saved.providers[0].id.clone();
    let detect = |revision| Operation::Detect {
        revision,
        id: id.clone(),
        model: Some("first".into()),
        billable: true,
    };
    let limited = send(&host, detect(saved.revision)).await?;
    assert!(matches!(
        send(&host, detect(limited.revision)).await,
        Err(Error::Limited(_))
    ));
    let mut replacement = draft(&second);
    replacement.id = Some(id.clone());
    let moved = send(&host, Operation::Save {
        revision: limited.revision,
        draft: replacement,
    })
    .await?;
    let checked = send(&host, detect(moved.revision)).await?;
    assert_eq!(
        checked.providers[0].models[0].status,
        ModelStatus::Supported
    );
    a.await??;
    b.await??;
    Ok(())
}
