#![cfg(feature = "local-models")]
#![allow(clippy::unwrap_used)]

use std::{
    collections::VecDeque,
    num::NonZeroU64,
    path::Path,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
};

use {
    async_trait::async_trait,
    futures_util::{StreamExt, stream},
    moonkit_provider_setup::{CancellationToken, Error, Result, local::*},
    moonkit_providers::local::{MLX_MODELS, MODEL_REGISTRY},
    url::Url,
};

#[derive(Default)]
struct Hub {
    requests: Mutex<Vec<Url>>,
    replies: Mutex<VecDeque<HubResponse>>,
}

fn body(bytes: &str) -> HubResponse {
    HubResponse {
        content_length: Some(bytes.len() as u64),
        chunks: stream::iter(
            bytes
                .as_bytes()
                .chunks(4)
                .map(|c| Ok(c.to_vec()))
                .collect::<Vec<_>>(),
        )
        .boxed(),
    }
}

impl Hub {
    fn new(bodies: &[&str]) -> Self {
        Self {
            replies: Mutex::new(bodies.iter().map(|data| body(data)).collect()),
            ..Default::default()
        }
    }

    fn stalled(cancel: CancellationToken) -> Self {
        let hub = Hub::default();
        let chunks = stream::iter([Ok(b"GGUF".to_vec())]).chain(stream::once(async move {
            cancel.cancel();
            std::future::pending().await
        }));
        hub.replies.lock().unwrap().push_back(HubResponse {
            content_length: None,
            chunks: chunks.boxed(),
        });
        hub
    }
}

#[async_trait]
impl HubTransport for Hub {
    async fn get(&self, url: Url) -> Result<HubResponse> {
        assert_eq!(url.host_str(), Some("huggingface.co"));
        self.requests.lock().unwrap().push(url);
        self.replies
            .lock()
            .unwrap()
            .pop_front()
            .ok_or(Error::HubStatus(404))
    }
}

async fn cache() -> (tempfile::TempDir, ModelCache) {
    let dir = tempfile::tempdir().unwrap();
    let cache = ModelCache::open(dir.path()).await.unwrap();
    (dir, cache)
}

#[tokio::test]
async fn search_filters_unsafe_ids_limits_output_and_cancels_while_reading() {
    let hub = Hub::new(&[
        r#"[{"id":"../escape"},{"id":"group/test","downloads":34},{"id":"group/other"}]"#,
    ]);
    let models = search_hf(
        &hub,
        Backend::Gguf,
        "one & two",
        1,
        &CancellationToken::new(),
    )
    .await
    .unwrap();
    assert_eq!(models[0].id, "group/test");
    assert_eq!(models[0].downloads, 34);
    assert_eq!(models.len(), 1);
    assert!(
        hub.requests.lock().unwrap()[0]
            .as_str()
            .contains("search=one+%26+two+gguf")
    );
    let cancel = CancellationToken::new();
    let stalled = Hub::stalled(cancel.clone());
    assert!(matches!(
        search_hf(&stalled, Backend::Mlx, "", 20, &cancel).await,
        Err(Error::Cancelled)
    ));
}

#[tokio::test]
async fn simultaneous_downloads_share_the_cache_and_only_one_reads_the_stream() {
    let (root, cache) = cache().await;
    let hub = Hub::new(&["GGUFfixture"]);
    let entry = LocalModelEntry::custom_gguf("org/test", "a/fixture 1.gguf").unwrap();
    let cancel = CancellationToken::new();
    let mut events = Vec::new();
    let mut other = Vec::new();
    let (one, two) = tokio::join!(
        cache.ensure_cached(&entry, &hub, &cancel, |e| events.push(e)),
        cache.ensure_cached(&entry, &hub, &cancel, |e| other.push(e)),
    );
    let one = one.unwrap();
    let two = two.unwrap();
    assert_eq!(one.path, two.path);
    assert_eq!(
        one.path,
        root.path().join("custom/org/test/a/fixture 1.gguf")
    );
    assert_eq!(std::fs::read(&one.path).unwrap(), b"GGUFfixture");
    assert_eq!(one.downloaded_bytes + two.downloaded_bytes, 11);
    events.extend(other);
    assert!(events.contains(&DownloadProgress::Cached));
    assert!(events.contains(&DownloadProgress::Transferring {
        downloaded: 11,
        total: Some(11)
    }));
    assert!(events.contains(&DownloadProgress::Complete { downloaded: 11 }));
    assert_eq!(
        hub.requests
            .lock()
            .unwrap()
            .iter()
            .map(Url::path)
            .collect::<Vec<_>>(),
        ["/org/test/resolve/main/a/fixture%201.gguf"]
    );
}

#[tokio::test]
async fn cancellation_short_body_and_wrong_magic_leave_no_cache_or_temporary_files() {
    let (root, cache) = cache().await;
    let entry = LocalModelEntry::custom_gguf("org/test", "file.gguf").unwrap();
    let cancel = CancellationToken::new();
    let stalled = Hub::stalled(cancel.clone());
    assert!(matches!(
        cache.ensure_cached(&entry, &stalled, &cancel, |_| {}).await,
        Err(Error::Cancelled)
    ));
    let bad = Hub::new(&["GGUFshort", "not-a-model"]);
    bad.replies.lock().unwrap()[0].content_length = Some(44);
    for _ in 0..2 {
        assert!(matches!(
            cache
                .ensure_cached(&entry, &bad, &CancellationToken::new(), |_| {})
                .await,
            Err(Error::InvalidWeights)
        ));
    }
    assert!(cache.cached_path(&entry).await.unwrap().is_none());
    assert!(
        std::fs::read_dir(root.path().join("custom/org/test"))
            .unwrap()
            .next()
            .is_none()
    );
}

const SHARDS: &str = r#"[{"type":"file","path":"config.json"},{"type":"file","path":"model.safetensors.index.json"},{"type":"file","path":"model-1.safetensors"},{"type":"file","path":"run.py"}]"#;

#[tokio::test]
async fn mlx_publishes_a_complete_tree_and_never_downloads_repository_code() {
    let (_root, cache) = cache().await;
    let entry = LocalModelEntry::custom_mlx("org/mlx").unwrap();
    let index = r#"{"weight_map":{"a":"model-1.safetensors"}}"#;
    let hub = Hub::new(&[SHARDS, "{}", index, "fixture"]);
    let stored = cache
        .ensure_cached(&entry, &hub, &CancellationToken::new(), |_| {})
        .await
        .unwrap();
    assert!(stored.path.ends_with("mlx/org__mlx"));
    assert_eq!(stored.downloaded_bytes, index.len() as u64 + 9);
    assert!(!stored.path.join("run.py").exists());
    assert_eq!(
        cache.cached_path(&entry).await.unwrap(),
        Some(stored.path.clone())
    );
    std::fs::remove_file(stored.path.join("model-1.safetensors")).unwrap();
    assert!(cache.cached_path(&entry).await.is_err());
}

#[tokio::test]
async fn cancelled_mlx_transfer_removes_the_stage_before_retrying() {
    let (root, cache) = cache().await;
    let entry = LocalModelEntry::custom_mlx("org/mlx").unwrap();
    let index = r#"{"weight_map":{"a":"model-1.safetensors"}}"#;
    let cancel = CancellationToken::new();
    let hub = Hub::new(&[SHARDS, "{}", index, "fixture"]);
    let result = cache
        .ensure_cached(&entry, &hub, &cancel, |event| {
            if matches!(event, DownloadProgress::Transferring { downloaded, .. } if downloaded > 0)
            {
                cancel.cancel();
            }
        })
        .await;
    assert!(matches!(result, Err(Error::Cancelled)), "{result:?}");
    let mlx = root.path().join("mlx");
    assert!(std::fs::read_dir(&mlx).unwrap().next().is_none());

    let retry = Hub::new(&[SHARDS, "{}", index, "fixture"]);
    let stored = cache
        .ensure_cached(&entry, &retry, &CancellationToken::new(), |_| {})
        .await
        .unwrap();
    assert_eq!(stored.path, mlx.join("org__mlx"));
    assert_eq!(std::fs::read_dir(mlx).unwrap().count(), 1);
}

#[tokio::test]
async fn unsafe_file_lists_or_missing_shards_fail_before_publishing() {
    let (_root, cache) = cache().await;
    let entry = LocalModelEntry::custom_mlx("org/mlx").unwrap();
    let hub = Hub::new(&[
        r#"[{"type":"file","path":"../escape.safetensors"}]"#,
        SHARDS,
        "{}",
        r#"{"weight_map":{"a":"missing.safetensors"}}"#,
        "fixture",
    ]);
    let cancel = CancellationToken::new();
    assert!(matches!(
        cache.ensure_cached(&entry, &hub, &cancel, |_| {}).await,
        Err(Error::InvalidCatalog)
    ));
    assert!(
        cache
            .ensure_cached(&entry, &hub, &cancel, |_| {})
            .await
            .is_err()
    );
    assert!(cache.cached_path(&entry).await.unwrap().is_none());
}

#[cfg(unix)]
#[tokio::test]
async fn custom_models_cannot_escape_through_an_intermediate_symlink() {
    let (root, cache) = cache().await;
    let other = tempfile::tempdir().unwrap();
    std::os::unix::fs::symlink(other.path(), root.path().join("custom")).unwrap();
    let entry = LocalModelEntry::custom_gguf("org/test", "file.gguf").unwrap();
    let hub = Hub::default();
    assert!(
        cache
            .ensure_cached(&entry, &hub, &CancellationToken::new(), |_| {})
            .await
            .is_err()
    );
    assert!(hub.requests.lock().unwrap().is_empty());
    assert!(other.path().read_dir().unwrap().next().is_none());
}

#[test]
fn hardware_gates_catalog_choices_and_resolves_legacy_ids() {
    let hw = Hardware {
        total_ram_gb: 8,
        gguf_available: true,
        mlx_available: false,
    };
    assert_eq!(hw.recommended_backend(), Some(Backend::Gguf));
    let picked = hw.suggested(Backend::Gguf).unwrap();
    hw.validate(&LocalModelEntry::registered(picked, Backend::Gguf).unwrap())
        .unwrap();
    for def in MODEL_REGISTRY {
        let entry = LocalModelEntry::registered(def.id, Backend::Gguf).unwrap();
        assert_eq!(
            hw.validate(&entry).is_ok(),
            def.min_ram_gb <= hw.total_ram_gb
        );
        assert_eq!(
            LocalModelEntry::registered(def.id, Backend::Mlx).is_ok(),
            def.has_mlx()
        );
    }
    for def in MLX_MODELS {
        let entry = LocalModelEntry::registered(def.id, Backend::Mlx).unwrap();
        assert!(matches!(
            hw.validate(&entry),
            Err(Error::BackendUnavailable)
        ));
    }
    let apple = Hardware {
        mlx_available: true,
        ..hw
    };
    assert_eq!(apple.recommended_backend(), Some(Backend::Mlx));
    assert!(apple.suggested(Backend::Mlx).is_some());
}

#[derive(Clone)]
struct Host {
    state: Arc<Mutex<ModelState>>,
    race: Arc<AtomicBool>,
    cancel_load: Arc<AtomicBool>,
    reject: Arc<AtomicBool>,
}

impl Host {
    fn new() -> Self {
        Self {
            state: Arc::new(Mutex::new(ModelState::Unloaded)),
            race: Arc::default(),
            cancel_load: Arc::default(),
            reject: Arc::default(),
        }
    }
}

#[async_trait]
impl LocalModelHost for Host {
    async fn hardware(&self) -> Result<Hardware> {
        Ok(Hardware {
            total_ram_gb: 8,
            gguf_available: true,
            mlx_available: false,
        })
    }

    async fn state(&self, _: &str) -> Result<ModelState> {
        Ok(*self.state.lock().unwrap())
    }

    async fn load(
        &self,
        _: &LocalModelEntry,
        path: &Path,
        cancel: &CancellationToken,
    ) -> Result<()> {
        assert!(path.ends_with("org/test/file.gguf"));
        if self.cancel_load.swap(false, Ordering::SeqCst) {
            cancel.cancel();
            std::future::pending::<()>().await;
        }
        *self.state.lock().unwrap() = ModelState::Idle {
            memory_bytes: 8,
            last_activity: NonZeroU64::new(10).unwrap(),
        };
        Ok(())
    }

    async fn unload(&self, _: &str, reason: UnloadReason) -> Result<bool> {
        let mut state = self.state.lock().unwrap();
        if self.race.swap(false, Ordering::SeqCst) {
            *state = ModelState::Active { memory_bytes: 8 };
        }
        let ModelState::Idle { last_activity, .. } = *state else {
            return Ok(false);
        };
        if matches!(reason, UnloadReason::Idle { last_activity: expected } if expected != last_activity)
        {
            return Ok(false);
        }
        *state = ModelState::Unloaded;
        Ok(true)
    }

    async fn remove(&self, _: &str) -> Result<()> {
        if self.reject.load(Ordering::SeqCst) {
            return Err(Error::BackendUnavailable);
        }
        *self.state.lock().unwrap() = ModelState::Unloaded;
        Ok(())
    }
}

#[tokio::test]
async fn lifecycle_rechecks_activity_respects_overrides_and_keeps_weights_on_removal() {
    let (_root, cache) = cache().await;
    let host = Host::new();
    let hub = Hub::new(&["GGUFtest"]);
    let mut manager =
        ModelLifecycleManager::new(host.clone(), LocalLlmConfig::default(), Some(15)).unwrap();
    let entry = LocalModelEntry::custom_gguf("org/test", "file.gguf").unwrap();
    let id = entry.id();
    manager.register(entry.clone()).await.unwrap();
    let cancel = CancellationToken::new();
    let (first, second) = tokio::join!(
        manager.load_model(id, &cache, &hub, &cancel, |_| {}),
        manager.load_model(id, &cache, &hub, &cancel, |_| {}),
    );
    assert_ne!(first.unwrap(), second.unwrap());
    assert_eq!(manager.next_idle_deadline().await.unwrap(), Some(25));
    assert!(manager.check_idle_models(24).await.unwrap().is_empty());
    manager.set_timeout(id, Some(0)).unwrap();
    assert!(manager.next_idle_deadline().await.unwrap().is_none());
    manager.set_timeout(id, Some(2)).unwrap();
    host.race.store(true, Ordering::SeqCst);
    assert!(manager.check_idle_models(25).await.unwrap().is_empty());
    assert!(manager.next_idle_deadline().await.unwrap().is_none());
    *host.state.lock().unwrap() = ModelState::Idle {
        memory_bytes: 8,
        last_activity: NonZeroU64::new(40).unwrap(),
    };
    assert_eq!(manager.check_idle_models(42).await.unwrap(), [id]);
    assert!(
        manager
            .load_model(id, &cache, &hub, &cancel, |_| {})
            .await
            .unwrap()
    );
    assert!(manager.unload_model(id).await.unwrap());
    let before = manager.config().clone();
    host.reject.store(true, Ordering::SeqCst);
    assert!(manager.remove_model(id).await.is_err());
    assert_eq!(manager.config(), &before);
    host.reject.store(false, Ordering::SeqCst);
    manager.remove_model(id).await.unwrap();
    assert!(manager.model_states().await.unwrap().is_empty());
    assert!(cache.cached_path(&entry).await.unwrap().is_some());
}

#[tokio::test]
async fn cancellation_during_host_load_keeps_the_cache_and_allows_a_retry() {
    let (_root, cache) = cache().await;
    let host = Host::new();
    host.cancel_load.store(true, Ordering::SeqCst);
    let entry = LocalModelEntry::custom_gguf("org/test", "file.gguf").unwrap();
    let id = entry.id();
    let config = LocalLlmConfig {
        models: vec![entry.clone()],
    };
    let manager = ModelLifecycleManager::new(host.clone(), config, None).unwrap();
    let hub = Hub::new(&["GGUFtest"]);
    let cancel = CancellationToken::new();
    assert!(matches!(
        manager.load_model(id, &cache, &hub, &cancel, |_| {}).await,
        Err(Error::Cancelled)
    ));
    assert_eq!(host.state(id).await.unwrap(), ModelState::Unloaded);
    let mut events = Vec::new();
    assert!(
        manager
            .load_model(id, &cache, &hub, &CancellationToken::new(), |e| events
                .push(e))
            .await
            .unwrap()
    );
    assert_eq!(events, [DownloadProgress::Cached]);
}

#[tokio::test]
async fn saved_local_files_require_a_valid_model_under_the_cache_root() {
    let (root, cache) = cache().await;
    let outside = tempfile::tempdir().unwrap();
    let hub = Hub::default();
    for dir in [outside.path(), root.path()] {
        let path = dir.join("existing.gguf");
        std::fs::write(&path, b"GGUFtest").unwrap();
        let entry: LocalModelEntry = serde_json::from_value(serde_json::json!({
            "model_id": "existing",
            "model_path": path,
        }))
        .unwrap();
        let result = cache
            .ensure_cached(&entry, &hub, &CancellationToken::new(), |_| {})
            .await;
        if dir == root.path() {
            assert_eq!(result.unwrap().path, path);
        } else {
            assert!(matches!(result, Err(Error::InvalidLocalModel)));
        }
    }
    assert!(hub.requests.lock().unwrap().is_empty());
}

#[tokio::test]
async fn catalog_and_legacy_entries_use_moltis_cache_locations() {
    let (root, cache) = cache().await;
    let def = &MODEL_REGISTRY[0];
    let gguf = LocalModelEntry::registered(def.id, Backend::Gguf).unwrap();
    assert_eq!(gguf.display_name(), def.display_name);
    let mlx: LocalModelEntry =
        serde_json::from_str(r#"{"model_id":"mlx-community/small","backend":"MLX"}"#).unwrap();
    let hub = Hub::new(&[
        "GGUFtest",
        r#"[{"type":"file","path":"config.json"},{"type":"file","path":"model.safetensors"}]"#,
        "{}",
        "weights",
    ]);
    for (entry, path) in [(gguf, def.gguf_filename), (mlx, "mlx/mlx-community__small")] {
        let stored = cache
            .ensure_cached(&entry, &hub, &CancellationToken::new(), |_| {})
            .await
            .unwrap();
        assert_eq!(stored.path, root.path().join(path));
    }
}

#[tokio::test]
async fn overlong_or_truncated_metadata_fails_closed() {
    for size in [3, 5 * 1024 * 1024] {
        let hub = Hub::new(&["[]"]);
        hub.replies.lock().unwrap()[0].content_length = Some(size);
        assert!(matches!(
            search_hf(&hub, Backend::Gguf, "", 1, &CancellationToken::new()).await,
            Err(Error::InvalidCatalog)
        ));
    }
}
