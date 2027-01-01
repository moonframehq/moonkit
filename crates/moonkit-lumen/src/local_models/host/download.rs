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
        local::{
            DownloadProgress, HubResponse, HubTransport, HuggingFace, LocalModelEntry, ModelCache,
        },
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
    let mut progress = Progress::new(tx);
    loop {
        let done = tokio::select! {
            changed = events.changed() => { changed.map_err(|_| Error::Protocol)?; false }
            result = &mut task => {
                result?;
                if !events.has_changed().map_err(|_| Error::Protocol)? {
                    return Ok(());
                }
                true
            }
        };
        let event = *events.borrow_and_update();
        if let Some(event) = event {
            progress.send(event).await?;
        }
        if done {
            return Ok(());
        }
    }
}

// A watch receiver can first observe a later byte count or even completion
// when the download advances several times in one poll. A cache hit is a
// separate, single-frame response and never starts a transfer.
struct Progress<'a> {
    tx: &'a mut OwnedWriteHalf,
    started: bool,
}

impl<'a> Progress<'a> {
    fn new(tx: &'a mut OwnedWriteHalf) -> Self {
        Self { tx, started: false }
    }

    async fn send(&mut self, event: DownloadProgress) -> Result<()> {
        if !self.started
            && matches!(
                event,
                DownloadProgress::Transferring { .. } | DownloadProgress::Complete { .. }
            )
        {
            wire::send(self.tx, &Reply::Progress(DownloadProgress::Starting)).await?;
        }
        self.started = true;
        wire::send(self.tx, &Reply::Progress(event)).await
    }
}

#[cfg(test)]
mod tests;
