use {
    super::*,
    crate::protocol::{MAX_FALLBACKS, ModelStatus, ProviderStreamTransport, Tuning, WireApi},
};

async fn save(host: &Host, revision: u64, url: &str) -> Result<Snapshot> {
    send(host, Operation::Save {
        revision,
        draft: draft(url),
    })
    .await
}

fn tune(revision: u64, choice: &str, fallbacks: &[&str]) -> Operation {
    Operation::Tune {
        revision,
        choice: choice.into(),
        tuning: Tuning {
            fallbacks: fallbacks.iter().map(|s| s.to_string()).collect(),
            ..Tuning::default()
        },
    }
}

#[tokio::test]
async fn routes_are_ordered_direct_and_scoped_to_the_current_profile() -> anyhow::Result<()> {
    let root = TempDir::new()?;
    let local = host(&root, "sheprd");
    let other = host(&root, "simple");
    let (url, server) = mock(vec![("GET /v1/models", 200, MODELS, false); 2]).await?;
    let (backup, secondary) = mock(vec![("GET /v1/models", 200, MODELS, false)]).await?;
    let foreign = save(&other, 0, &url)
        .await?
        .default_choice
        .ok_or(Error::Missing)?;
    let one = save(&local, 0, &url).await?;
    let state = save(&local, one.revision, &backup).await?;
    assert!(state.supports_routing);
    let [a, b] = state.providers[0].models.as_slice() else {
        return Err(Error::Missing.into());
    };
    let [c, d] = state.providers[1].models.as_slice() else {
        return Err(Error::Missing.into());
    };
    let (a, b, c, d) = (&a.choice, &b.choice, &c.choice, &d.choice);

    for invalid in [
        vec![""],
        vec!["first"],
        vec![foreign.as_str()],
        vec![a],
        vec![b, b],
        vec![&state.providers[1].id],
        vec![c; MAX_FALLBACKS + 1],
    ] {
        let result = send(&local, tune(state.revision, a, &invalid)).await;
        assert!(matches!(result, Err(Error::Route)));
    }
    assert_eq!(local.load()?.snapshot("sheprd"), state);

    let child = send(&local, tune(state.revision, c, &[d])).await?;
    let saved = send(&local, tune(child.revision, a, &[c, b])).await?;
    let restart = host(&root, "sheprd");
    let snapshot = restart.load()?.snapshot("sheprd");
    assert_eq!(saved, snapshot);
    let list = &snapshot.providers[0].models[0].tuning.fallbacks;
    assert_eq!(list, &[c.clone(), b.clone()]);
    assert!(!list.contains(d));
    for choice in list {
        let resolved = resolve_on(restart.clone(), Some(choice)).await?;
        assert_eq!(resolved.choice, *choice);
        let provider = if choice == c {
            &state.providers[1]
        } else {
            &state.providers[0]
        };
        assert_eq!(resolved.provider.name(), provider.id);
    }

    let disabled = send(&local, Operation::Enable {
        revision: saved.revision,
        id: state.providers[1].id.clone(),
        enabled: false,
    })
    .await?;
    assert!(
        disabled
            .providers
            .iter()
            .flat_map(|p| &p.models)
            .all(|m| m.tuning.fallbacks.is_empty())
    );
    assert!(matches!(
        send(&local, tune(disabled.revision, a, &[c])).await,
        Err(Error::Route)
    ));
    assert!(matches!(
        send(&local, tune(disabled.revision, c, &[b])).await,
        Err(Error::Route)
    ));
    server.await??;
    secondary.await??;
    Ok(())
}

#[tokio::test]
async fn reject_unavailable_or_ambiguous_targets_before_resolution() -> anyhow::Result<()> {
    let root = TempDir::new()?;
    let store = host(&root, "simple");
    let (url, server) = mock(vec![("GET /v1/models", 200, MODELS, false)]).await?;
    let saved = save(&store, 0, &url).await?;
    let models = &saved.providers[0].models;
    let a = &models[0].choice;
    let b = &models[1].choice;
    let routed = send(&store, tune(saved.revision, a, &[b])).await?;
    for status in [
        ModelStatus::Unsupported,
        ModelStatus::Unavailable,
        ModelStatus::Limited,
    ] {
        let mut state = store.load()?;
        state.accounts[0].provider.models[1].status = status;
        assert!(matches!(state.validate_routes(), Err(Error::Route)));
        state.clear_stale_routes()?;
        assert!(
            state.accounts[0].provider.models[0]
                .tuning
                .fallbacks
                .is_empty()
        );
    }
    let mut damaged = store.load()?;
    let p = &mut damaged.accounts[0].provider;
    p.ready = false;
    assert!(damaged.validate_routes().is_err());
    let disabled = send(&store, Operation::Model {
        revision: routed.revision,
        choice: b.clone(),
        enabled: false,
        favorite: false,
        reasoning: None,
    })
    .await?;
    assert!(disabled.providers[0].models[0].tuning.fallbacks.is_empty());
    assert!(matches!(
        send(&store, tune(disabled.revision, a, &[b])).await,
        Err(Error::Route)
    ));

    let mut damaged = store.load()?;
    let p = &mut damaged.accounts[0].provider;
    p.models[0].tuning.fallbacks = vec![b.clone()];
    p.models[1].enabled = true;
    let mut duplicate = p.models[1].clone();
    duplicate.id = "third".into();
    p.models.push(duplicate);
    std::fs::write(
        store.dir.join("settings.json"),
        serde_json::to_vec(&damaged)?,
    )?;
    assert!(matches!(
        resolve_on(store, Some(a)).await,
        Err(Error::Route)
    ));
    server.await??;
    Ok(())
}

#[cfg(unix)]
#[tokio::test]
async fn replacing_a_grant_revokes_incoming_and_outgoing_routes_even_at_the_same_url()
-> anyhow::Result<()> {
    let root = TempDir::new()?;
    let store = host(&root, "sheprd");
    let (url, server) = mock(vec![
        ("GET /v1/models", 200, MODELS, true),
        ("GET /v1/models", 200, MODELS, true),
    ])
    .await?;
    let (other, secondary) = mock(vec![("GET /v1/models", 200, MODELS, false)]).await?;
    let one = save(&store, 0, &other).await?;
    let mut keyed = draft(&url);
    keyed.key = Some("fixture-secret".into());
    let two = send(&store, Operation::Save {
        revision: one.revision,
        draft: keyed.clone(),
    })
    .await?;
    let a = &two.providers[0].models[0].choice;
    let b = &two.providers[1].models[0].choice;
    let c = &two.providers[1].models[1].choice;
    let three = send(&store, tune(two.revision, a, &[b])).await?;
    let four = send(&store, tune(three.revision, b, &[c])).await?;
    keyed.id = Some(two.providers[1].id.clone());
    let reset = send(&store, Operation::Save {
        revision: four.revision,
        draft: keyed,
    })
    .await?;
    assert_eq!(reset.providers[0].models[0].choice, *a);
    assert_ne!(reset.providers[1].models[0].choice, *b);
    assert!(
        reset
            .providers
            .iter()
            .flat_map(|p| &p.models)
            .all(|m| m.tuning.fallbacks.is_empty())
    );
    assert!(matches!(
        resolve_on(store, Some(b)).await,
        Err(Error::Missing)
    ));
    server.await??;
    secondary.await??;
    Ok(())
}

#[test]
fn socket_transports_require_a_compatible_responses_route() {
    for transport in [
        ProviderStreamTransport::Auto,
        ProviderStreamTransport::Websocket,
    ] {
        let mut options = Tuning {
            stream_transport: Some(transport),
            ..Tuning::default()
        };
        for kind in [
            "custom",
            "openai-codex",
            "github-copilot",
            "anthropic",
            "openai",
        ] {
            assert!(tuning::validate(kind, &options).is_err());
        }
        options.wire_api = Some(WireApi::ChatCompletions);
        assert!(tuning::validate("custom", &options).is_err());
        options.wire_api = Some(WireApi::Responses);
        assert!(tuning::validate("custom", &options).is_ok());
        assert!(tuning::validate("openai-codex", &options).is_err());
    }
    let options = Tuning {
        stream_transport: Some(ProviderStreamTransport::Sse),
        ..Tuning::default()
    };
    assert!(tuning::validate("openai-codex", &options).is_ok());
}

#[tokio::test]
async fn resolved_transport_uses_upgrade_and_only_auto_retries_setup_on_sse() -> anyhow::Result<()>
{
    let root = TempDir::new()?;
    let store = host(&root, "sheprd");
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let url = format!("http://{}/v1", listener.local_addr()?);
    let fixture = tokio::spawn(async move {
        for (route, status, data) in [
            ("GET /v1/models", 200, MODELS),
            ("GET /v1/responses", 404, "{}"),
            ("GET /v1/responses", 404, "{}"),
            ("POST /v1/responses", 400, "{}"),
            ("POST /v1/responses", 400, "{}"),
        ] {
            let (mut socket, payload) = receive(&listener, route, false).await?;
            if route.starts_with("POST") {
                let json: serde_json::Value = serde_json::from_slice(&payload)?;
                assert_eq!(json["stream"], true);
                assert_eq!(json["model"], "first");
            }
            let reply = format!(
                "HTTP/1.1 {status} Fixture\r\nConnection: close\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{data}",
                data.len()
            );
            socket.write_all(reply.as_bytes()).await?;
        }
        io::Result::Ok(())
    });
    let mut state = save(&store, 0, &url).await?;
    let choice = state.default_choice.clone().ok_or(Error::Missing)?;
    for transport in [
        ProviderStreamTransport::Websocket,
        ProviderStreamTransport::Auto,
        ProviderStreamTransport::Sse,
    ] {
        state = send(&store, Operation::Tune {
            revision: state.revision,
            choice: choice.clone(),
            tuning: Tuning {
                stream_transport: Some(transport),
                wire_api: Some(WireApi::Responses),
                ..Tuning::default()
            },
        })
        .await?;
        let resolved = resolve_on(store.clone(), Some(&choice)).await?;
        let mut events = resolved
            .provider
            .stream(vec![moonkit_llm::ChatMessage::user("fixture")]);
        let next = std::future::poll_fn(|cx| events.as_mut().poll_next(cx));
        assert!(matches!(
            tokio::time::timeout(Duration::from_secs(3), next).await?,
            Some(moonkit_llm::StreamEvent::Error(_))
        ));
    }
    tokio::time::timeout(Duration::from_secs(3), fixture).await???;
    Ok(())
}
