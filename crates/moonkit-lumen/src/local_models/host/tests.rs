use std::sync::Arc;

use {
    futures_util::{StreamExt, stream},
    moonkit_llm::{ChatMessage, CompletionResponse, EventStream, LlmProvider, StreamEvent, Usage},
    moonkit_provider_setup::{
        CancellationToken, Result as SetupResult,
        local::{DownloadProgress, HubResponse, HubTransport},
    },
    serde_json::Value,
    tokio::{net::UnixStream, sync::Notify},
};

use {
    super::{
        Action, Error, Failure, LocalModelEntry, ModelCache, Profile, Reply, Service, download,
        session,
    },
    crate::local_models::wire::{self, Prompt, Request},
};

fn request() -> anyhow::Result<Request> {
    Ok(Request {
        version: wire::VERSION,
        profile: Profile::Simple,
        action: Action::Stream(Prompt {
            entry: LocalModelEntry::custom_gguf("fixture/test", "small.gguf")?,
            messages: vec![],
            tools: vec![],
        }),
    })
}

#[tokio::test]
async fn profile_or_version_mismatch_never_dispatches() -> anyhow::Result<()> {
    for (version, profile) in [(0, Profile::Simple), (wire::VERSION, Profile::Sheprd)] {
        let (mut client, server) = UnixStream::pair()?;
        let mut req = request()?;
        req.profile = profile;
        req.version = version;
        wire::send(&mut client, &req).await?;
        let result = session::handle(server, Profile::Simple, async |_, _, _| {
            Ok(Reply::Done(Usage::default()))
        })
        .await;
        assert!(matches!(result, Err(Error::Protocol)));
    }
    Ok(())
}

#[tokio::test]
async fn preparing_a_turn_does_not_fetch_missing_weights() -> anyhow::Result<()> {
    let dir = tempfile::tempdir()?;
    let service = Service::new(Profile::Simple, dir.path()).await?;
    let (mut client, server) = UnixStream::pair()?;
    let mut req = request()?;
    req.action = Action::Prepare(LocalModelEntry::custom_gguf("fixture/test", "small.gguf")?);
    wire::send(&mut client, &req).await?;
    service.handle(server).await?;
    assert!(matches!(
        wire::receive::<Reply>(&mut client).await?,
        Reply::Failed(Failure::Missing)
    ));
    assert!(service.vacant().await?);
    assert!(dir.path().read_dir()?.next().is_none());
    Ok(())
}

#[tokio::test]
async fn an_inference_cache_miss_does_not_download_or_register_anything() -> anyhow::Result<()> {
    let dir = tempfile::tempdir()?;
    let service = Service::new(Profile::Simple, dir.path()).await?;
    let (mut client, server) = UnixStream::pair()?;
    wire::send(&mut client, &request()?).await?;
    service.handle(server).await?;
    assert!(matches!(
        wire::receive::<Reply>(&mut client).await?,
        Reply::Failed(Failure::Missing)
    ));
    assert!(service.vacant().await?);
    assert!(service.next_deadline().await?.is_none());
    assert!(dir.path().read_dir()?.next().is_none());
    Ok(())
}

struct Fixture {
    release: Arc<Notify>,
    dropped: CancellationToken,
}

#[async_trait::async_trait]
impl LlmProvider for Fixture {
    fn name(&self) -> &str {
        "fixture"
    }

    fn id(&self) -> &str {
        "small"
    }

    fn context_window(&self) -> u32 {
        8192
    }

    fn supports_tools(&self) -> bool {
        true
    }

    async fn complete(
        &self,
        _: &[ChatMessage],
        _: &[Value],
    ) -> moonkit_llm::Result<CompletionResponse> {
        Err(moonkit_llm::Error::Unavailable)
    }

    fn stream(&self, _: Vec<ChatMessage>) -> EventStream<'_> {
        Box::pin(async_stream::stream! {
            let _guard = self.dropped.clone().drop_guard();
            yield StreamEvent::Delta("first".into());
            self.release.notified().await;
            yield StreamEvent::ToolCallStart{id:"call-id".into(),name:"read".into(),index:0,metadata:None};
            yield StreamEvent::ToolCallArgumentsDelta{index:0,delta:"{}".into()};
            yield StreamEvent::ToolCallComplete{index:0};
            yield StreamEvent::Done(Usage {output_tokens: 5, ..Usage::default()});
        })
    }

    fn stream_with_tools(&self, messages: Vec<ChatMessage>, _: Vec<Value>) -> EventStream<'_> {
        self.stream(messages)
    }
}

#[tokio::test]
async fn deltas_arrive_before_the_gate_and_disconnect_drops_the_native_stream() -> anyhow::Result<()>
{
    for interrupt in [true, false] {
        let (mut client, server) = UnixStream::pair()?;
        let release = Arc::new(Notify::new());
        let dropped = CancellationToken::new();
        let fixture = Fixture {
            release: release.clone(),
            dropped: dropped.clone(),
        };
        let worker = tokio::spawn(async move {
            session::handle(server, Profile::Simple, async |action, tx, _| {
                let Action::Stream(prompt) = action else {
                    return Err(Error::Protocol);
                };
                session::stream(&fixture, prompt, tx).await
            })
            .await
        });
        wire::send(&mut client, &request()?).await?;
        let event = wire::receive::<Reply>(&mut client).await?.event()?;
        assert!(matches!(event, StreamEvent::Delta(text) if text == "first"));
        assert!(!dropped.is_cancelled());
        if interrupt {
            drop(client);
        } else {
            release.notify_one();
            let mut events = Vec::new();
            for _ in 0..4 {
                events.push(wire::receive::<Reply>(&mut client).await?.event()?);
            }
            assert!(matches!(&events[..], [
                StreamEvent::ToolCallStart { id, name, index:0, .. },
                StreamEvent::ToolCallArgumentsDelta { index:0, delta },
                StreamEvent::ToolCallComplete{index:0},
                StreamEvent::Done(Usage{output_tokens:5,..})
            ] if id=="call-id" && name=="read" && delta=="{}"));
        }
        worker.await??;
        assert!(dropped.is_cancelled());
    }
    Ok(())
}

struct InMemory;

#[async_trait::async_trait]
impl HubTransport for InMemory {
    async fn get(&self, url: url::Url) -> SetupResult<HubResponse> {
        assert_eq!(url.path(), "/fixture/test/resolve/main/small.gguf");
        Ok(HubResponse {
            content_length: Some(8),
            chunks: stream::iter([Ok(b"GGUF".to_vec()), Ok(b"test".to_vec())]).boxed(),
        })
    }
}

#[tokio::test]
async fn download_progress_and_cached_weights_use_the_private_transport() -> anyhow::Result<()> {
    let dir = tempfile::tempdir()?;
    let cache = ModelCache::open(dir.path()).await?;
    let entry = LocalModelEntry::custom_gguf("fixture/test", "small.gguf")?;
    let (mut client, server) = UnixStream::pair()?;
    let (_, mut tx) = server.into_split();
    download::transfer_with(
        &cache,
        &entry,
        &mut tx,
        &CancellationToken::new(),
        &InMemory,
    )
    .await?;
    let mut saw_start = false;
    loop {
        #[allow(
            clippy::wildcard_enum_match_arm,
            reason = "Reject all unexpected transfer frames"
        )]
        match wire::receive::<Reply>(&mut client).await? {
            Reply::Progress(DownloadProgress::Starting) => saw_start = true,
            Reply::Progress(DownloadProgress::Transferring { .. }) => {},
            Reply::Progress(DownloadProgress::Complete { downloaded: 8 }) => break,
            _ => anyhow::bail!("unexpected transfer response"),
        }
    }
    assert!(saw_start);
    assert!(cache.cached_path(&entry).await?.is_some());
    Ok(())
}

#[test]
fn interrupted_generation_is_not_reported_as_a_rejected_prompt() {
    assert_eq!(
        session::inference_error(moonkit_llm::Error::ContextLengthInterrupted),
        Failure::ContextInterrupted
    );
    assert_eq!(
        session::inference_error(moonkit_llm::Error::ContextLengthExceeded),
        Failure::Context
    );
}

#[tokio::test]
async fn inspections_share_one_probe_per_management_action() -> anyhow::Result<()> {
    use super::{Hardware, HardwareCache, Operation};
    let cache = HardwareCache::default();
    let mut calls = 0;
    let mut probe = async || {
        calls += 1;
        Ok(Hardware {
            total_ram_gb: 8,
            gguf_available: true,
            mlx_available: false,
        })
    };
    for _ in 0..2 {
        cache
            .for_operation(&Operation::Hardware, &mut probe)
            .await?;
        for i in 0..5 {
            let entry = LocalModelEntry::custom_gguf("fixture/test", &format!("model-{i}.gguf"))?;
            cache
                .for_operation(&Operation::Inspect(entry), &mut probe)
                .await?;
        }
    }
    assert_eq!(calls, 2);
    Ok(())
}

#[tokio::test]
async fn stale_registrations_reconcile_even_with_idle_eviction_disabled() -> anyhow::Result<()> {
    use super::{LocalHost, LocalLlmConfig, ModelLifecycleManager, reconcile};
    let mut old = LocalModelEntry::custom_gguf("fixture/test", "small.gguf")?;
    old.idle_timeout_secs = Some(0);
    let mut manager = ModelLifecycleManager::new(
        LocalHost::default(),
        LocalLlmConfig {
            models: vec![old.clone()],
        },
        None,
    )?;
    let mut expected = old;
    expected.idle_timeout_secs = Some(30);
    reconcile(&mut manager, &expected).await?;
    assert_eq!(manager.config().models, [expected.clone()]);
    expected.gpu_layers = 1;
    expected.idle_timeout_secs = Some(0);
    reconcile(&mut manager, &expected).await?;
    assert!(manager.config().models.is_empty());
    Ok(())
}

#[tokio::test]
async fn queued_cold_loads_do_not_block_warm_registration_checks() -> anyhow::Result<()> {
    use super::{LocalHost, LocalLlmConfig, ModelLifecycleManager, RwLockWriteGuard};
    let dir = tempfile::tempdir()?;
    let service = Service::new(Profile::Simple, dir.path()).await?;
    let warm = LocalModelEntry::custom_gguf("fixture/test", "warm.gguf")?;
    let cold = LocalModelEntry::custom_gguf("fixture/test", "cold.gguf")?;
    let (permit, mut manager) = service.transition().await?;
    *manager = ModelLifecycleManager::new(
        LocalHost::default(),
        LocalLlmConfig {
            models: vec![warm.clone(), cold.clone()],
        },
        None,
    )?;
    let loading = RwLockWriteGuard::downgrade(manager);
    let cancel = CancellationToken::new();
    let mut queued = std::pin::pin!(service.load(&cold, &cancel));
    assert!(futures_util::poll!(&mut queued).is_pending());
    {
        let registrations = service.0.manager.try_read()?;
        assert!(registrations.config().models.contains(&warm));
        let mut stale = warm;
        stale.gpu_layers += 1;
        assert!(!registrations.config().models.contains(&stale));
    }
    drop((loading, permit));
    assert!(matches!(
        queued.await,
        Err(Error::Rejected(Failure::Missing))
    ));
    Ok(())
}
