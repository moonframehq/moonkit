use std::{
    path::Path,
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
    },
};

use {
    futures_util::StreamExt,
    moonkit_provider_setup::{
        CancellationToken, Error as SetupError, Result as SetupResult,
        local::{HubResponse, HubTransport, HuggingFace, LocalModelEntry, ModelCache},
    },
    tokio::{net::unix::OwnedWriteHalf, sync::watch},
    url::Url,
};

use {
    super::{Error, Reply, Result},
    crate::local_models::wire,
};

/// Inference and load operations cannot trigger a download, even if cached
/// files disappear after the existence check.
pub(super) struct Offline;

#[async_trait::async_trait]
impl HubTransport for Offline {
    async fn get(&self, _: Url) -> SetupResult<HubResponse> {
        Err(SetupError::AccessDenied)
    }
}

const MAX_BYTES: u64 = 64 << 30;
const RESERVE_BYTES: u64 = 2 << 30;

fn capacity() -> SetupError {
    SetupError::Cache(std::io::ErrorKind::StorageFull.into())
}

struct Budget<T> {
    transport: T,
    left: Arc<AtomicU64>,
}

#[async_trait::async_trait]
impl<T: HubTransport> HubTransport for Budget<T> {
    async fn get(&self, url: Url) -> SetupResult<HubResponse> {
        let reply = self.transport.get(url).await?;
        let left = self.left.clone();
        if reply
            .content_length
            .is_some_and(|n| n > left.load(Ordering::Relaxed))
        {
            return Err(capacity());
        }
        let chunks = reply
            .chunks
            .map(move |chunk| {
                let bytes = chunk?;
                #[allow(deprecated, reason = "AtomicU64::try_update requires Rust 1.95")]
                left.fetch_update(Ordering::Relaxed, Ordering::Relaxed, |n| {
                    n.checked_sub(bytes.len() as u64)
                })
                .map_err(|_| capacity())?;
                Ok(bytes)
            })
            .boxed();
        Ok(HubResponse {
            content_length: reply.content_length,
            chunks,
        })
    }
}

pub(super) async fn transfer(
    root: &Path,
    cache: &ModelCache,
    entry: &LocalModelEntry,
    tx: &mut OwnedWriteHalf,
    cancel: &CancellationToken,
) -> Result<()> {
    let root = root.to_owned();
    let free = tokio::task::spawn_blocking(move || {
        let stat = rustix::fs::statvfs(&root)?;
        Ok::<_, rustix::io::Errno>(stat.f_bavail.saturating_mul(stat.f_frsize))
    })
    .await?
    .map_err(std::io::Error::from)?;
    let hub = Budget {
        transport: HuggingFace::public()?,
        left: Arc::new(AtomicU64::new(
            free.saturating_sub(RESERVE_BYTES).min(MAX_BYTES),
        )),
    };
    transfer_with(cache, entry, tx, cancel, &hub).await
}

pub(super) async fn transfer_with(
    cache: &ModelCache,
    entry: &LocalModelEntry,
    tx: &mut OwnedWriteHalf,
    cancel: &CancellationToken,
    hub: &impl HubTransport,
) -> Result<()> {
    let (sender, mut events) = watch::channel(None);
    let task = cache.ensure_cached(entry, hub, cancel, |event| {
        sender.send_replace(Some(event));
    });
    tokio::pin!(task);
    loop {
        let done = tokio::select! {
            changed = events.changed() => { changed.map_err(|_| Error::Protocol)?; false }
            result = &mut task => { result?; true }
        };
        let event = *events.borrow_and_update();
        if let Some(event) = event {
            wire::send(tx, &Reply::Progress(event)).await?;
        }
        if done {
            return Ok(());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Synthetic;

    #[async_trait::async_trait]
    impl HubTransport for Synthetic {
        async fn get(&self, url: Url) -> SetupResult<HubResponse> {
            Ok(HubResponse {
                content_length: (url.path() == "/declared").then_some(8),
                chunks: futures_util::stream::iter([Ok(vec![0; 4]), Ok(vec![0; 4])]).boxed(),
            })
        }
    }

    #[tokio::test]
    async fn the_download_limit_spans_all_shards_even_without_content_lengths() -> anyhow::Result<()>
    {
        let budget = Budget {
            transport: Synthetic,
            left: Arc::new(AtomicU64::new(12)),
        };
        let url = Url::parse("https://fixture.invalid/declared")?;
        let mut first = budget.get(url.clone()).await?;
        assert!(first.chunks.next().await.is_some_and(|chunk| chunk.is_ok()));
        assert!(first.chunks.next().await.is_some_and(|chunk| chunk.is_ok()));
        assert!(
            matches!(budget.get(url.clone()).await, Err(SetupError::Cache(e)) if e.kind() == std::io::ErrorKind::StorageFull)
        );
        let mut next = budget.get(url.join("/unknown")?).await?;
        assert!(next.chunks.next().await.is_some_and(|chunk| chunk.is_ok()));
        assert!(
            matches!(next.chunks.next().await, Some(Err(SetupError::Cache(e))) if e.kind() == std::io::ErrorKind::StorageFull)
        );
        Ok(())
    }
}
