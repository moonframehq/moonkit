//! Offline catalog and service fixtures. Do not run a native loader or
//! send requests to a model hub.
use {
    super::*, crate::providers::credentials::Store, moonkit_provider_setup::local::HubResponse,
    std::cell::Cell,
};

struct Catalog;

#[async_trait::async_trait]
impl HubTransport for Catalog {
    async fn get(&self, url: url::Url) -> moonkit_provider_setup::Result<HubResponse> {
        assert_eq!(url.host_str(), Some("huggingface.co"));
        assert_eq!(url.path(), "/api/models");
        assert!(
            url.query_pairs()
                .any(|(key, value)| key == "search" && value == "demo gguf")
        );
        let bytes = br#"[{"id":"demo/repo","downloads":42,"likes":3},{"id":"../path"}]"#.to_vec();
        Ok(HubResponse {
            content_length: Some(bytes.len() as u64),
            chunks: Box::pin(futures_util::stream::iter([Ok(bytes)])),
        })
    }
}

fn status() -> Status {
    Status {
        hardware: Hardware {
            total_ram_gb: 16,
            gguf_available: true,
            mlx_available: false,
        },
        cached: true,
        state: ModelState::Unloaded,
    }
}

fn download() -> LocalAction {
    LocalAction::Download {
        backend: "GGUF".into(),
        id: "demo/repo".into(),
        filename: Some("demo.gguf".into()),
        consent: true,
    }
}

#[tokio::test]
async fn suggestions_search_sources_and_byte_progress_are_bounded() -> Result<()> {
    let hardware = hardware(status().hardware)?;
    assert_eq!(hardware.backends, ["GGUF"]);
    assert!(hardware.suggestions.iter().any(|s| s.backend == "GGUF"));
    let results = search(&Catalog, Backend::Gguf, " demo ", &CancellationToken::new()).await?;
    assert_eq!(results, vec![LocalSearchResult {
        id: "demo/repo".into(),
        downloads: 42,
        likes: 3
    }]);
    assert!(source(Backend::Gguf, "demo/repo", Some("../escape.gguf")).is_err());
    assert!(source(Backend::Gguf, "demo/repo", None).is_err());
    assert!(source(Backend::Mlx, "https://untrusted.invalid", None).is_err());
    assert!(
        progress(DownloadProgress::Transferring {
            downloaded: 32,
            total: Some(64)
        })
        .contains("50.0%")
    );
    assert!(
        progress(DownloadProgress::Transferring {
            downloaded: 32,
            total: None
        })
        .contains("32 bytes")
    );
    Ok(())
}

#[tokio::test]
async fn confirmed_download_persists_only_after_success_and_preserves_the_choice() -> Result<()> {
    let root = tempfile::tempdir()?;
    let host = Host {
        dir: root.path().join("sheprd"),
        profile: "sheprd".into(),
        store: Store::File,
    };
    let token = CancellationToken::new();
    let downloaded = Cell::new(false);
    let service = async |operation| {
        if let Operation::Download(entry) = operation {
            assert_eq!(entry.display_name(), "demo.gguf");
            downloaded.set(true);
        }
        Ok(status())
    };
    let apply_action =
        async |action| apply(&host, host.load()?, action, &token, &|_| Ok(()), &service).await;
    let saved = apply_action(download()).await?;
    assert!(downloaded.get());
    let choice = saved.default_choice.ok_or(Error::Missing)?;
    let id = saved.providers[0].models[0].id.clone();
    assert_eq!(
        saved.local.ok_or(Error::Missing)?.models[0].state,
        "unloaded"
    );
    assert_eq!(host.load()?.resolve(Some(&choice))?.1.id, id);
    downloaded.set(false);
    for action in [
        LocalAction::Load { id: id.clone() },
        LocalAction::Unload { id: id.clone() },
        LocalAction::Settings {
            id: id.clone(),
            gpu_layers: 3,
            idle_timeout_secs: Some(0),
        },
    ] {
        let saved = apply_action(action).await?;
        assert_eq!(saved.default_choice.as_ref(), Some(&choice));
    }
    let updated = host.load()?;
    let entry = updated.accounts[0].local.as_ref().ok_or(Error::Missing)?;
    assert_eq!((entry.gpu_layers, entry.idle_timeout_secs), (3, Some(0)));
    let removed = apply_action(LocalAction::Remove { id, consent: true }).await?;
    assert!(removed.providers.is_empty());
    assert!(host.load()?.selection_required);
    assert!(!downloaded.get());
    token.cancel();
    let aborted = apply(
        &host,
        host.load()?,
        download(),
        &token,
        &|_| Ok(()),
        &service,
    )
    .await;
    assert!(matches!(aborted, Err(Error::Cancelled)));
    assert!(host.load()?.accounts.is_empty());
    Ok(())
}
