//! Moonkit's runner limits one batch in one process. A new settings action
//! starts a new helper, so reserve the same capacity across helpers too.
use {
    crate::private_file,
    moonkit_llm::{self as llm, LlmProvider},
    moonkit_provider_setup::ProbeStatus,
    serde::{Deserialize, Serialize},
    sha2::{Digest, Sha256},
    std::{
        fs::{self, File, TryLockError},
        io::{Read, Write},
        path::{Path, PathBuf},
        sync::{
            Arc,
            atomic::{AtomicU64, Ordering},
        },
        time::{Duration, SystemTime, UNIX_EPOCH},
    },
    tempfile::NamedTempFile,
    uuid::Uuid,
};

use super::{
    error::{Error, Result},
    store::Host,
};

// Match ProbeRunner's default concurrency. Each batch targets a single
// instance, whose serial checks occupy at most one global slot.
const PARALLEL: usize = 8;
const MAX_WAIT_MS: u64 = 86_400_000;

#[derive(Serialize, Deserialize, Default)]
struct Backoff {
    #[serde(default)]
    scope: Option<[u8; 32]>,
    until_ms: u64,
    delay_ms: u64,
}

pub(super) struct Permit {
    host: Host,
    revision: u64,
    scope: [u8; 32],
    _global: ProbeLock,
    _instance: ProbeLock,
    path: PathBuf,
    previous: Backoff,
    retry_ms: Arc<AtomicU64>,
    pub(super) retry_at: Option<u64>,
}

struct ProbeLock(File);

impl Drop for ProbeLock {
    fn drop(&mut self) {
        // A concurrent fork can keep the open file description alive until
        // exec. Release immediately, including on a failed slot reservation.
        let _ = self.0.unlock();
    }
}

fn try_lock(path: &Path) -> Result<Option<ProbeLock>> {
    private_file::prepare(path)?;
    let file = File::options().read(true).write(true).open(path)?;
    match file.try_lock() {
        Ok(()) => Ok(Some(ProbeLock(file))),
        Err(TryLockError::WouldBlock) => Ok(None),
        Err(TryLockError::Error(error)) => Err(error.into()),
    }
}

pub(super) fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64
}

impl Permit {
    fn scope(account: &super::settings::Account) -> Result<[u8; 32]> {
        let p = &account.provider;
        // An instance id survives edits. A previous destination's 429 must
        // not block a different origin or a newly authorized account.
        Ok(Sha256::digest(serde_json::to_vec(&(&p.kind, &p.endpoint, account.slot))?).into())
    }

    fn previous(path: &Path, scope: [u8; 32]) -> Result<Backoff> {
        if !private_file::check_existing(path)? {
            return Ok(Backoff::default());
        }
        let previous: Backoff = serde_json::from_reader(File::open(path)?.take(256))?;
        // Preserve existing unscoped cooldowns until they expire.
        if previous.scope.is_some_and(|saved| saved != scope) {
            return Ok(Backoff::default());
        }
        Ok(previous)
    }

    pub(super) fn deadline(host: &Host, account: &super::settings::Account) -> Result<u64> {
        let id = Uuid::parse_str(&account.provider.id).map_err(|_| Error::Invalid)?;
        let path = host.dir.join(format!("probe-{id}.json"));
        Ok(Self::previous(&path, Self::scope(account)?)?.until_ms)
    }

    pub(super) fn acquire(
        host: &Host,
        account: &super::settings::Account,
        revision: u64,
    ) -> Result<Self> {
        Self::reserve(host, &account.provider.id, revision, Self::scope(account)?)
    }

    fn reserve(host: &Host, id: &str, revision: u64, scope: [u8; 32]) -> Result<Self> {
        let id = Uuid::parse_str(id).map_err(|_| Error::Invalid)?;
        let instance = try_lock(&host.dir.join(format!("probe-{id}.lock")))?.ok_or(Error::Busy)?;
        let path = host.dir.join(format!("probe-{id}.json"));
        let previous = Self::previous(&path, scope)?;
        let wait = previous.until_ms.saturating_sub(now_ms());
        if wait > 0 {
            return Err(Error::Limited(wait.div_ceil(1000)));
        }
        let shared = host.dir.parent().ok_or(Error::Invalid)?.join("probe-slots");
        for slot in 0..PARALLEL {
            let Some(global) = try_lock(&shared.join(format!("{slot}.lock")))? else {
                continue;
            };
            return Ok(Self {
                host: host.clone(),
                revision,
                scope,
                _global: global,
                _instance: instance,
                path,
                previous,
                retry_ms: Arc::default(),
                retry_at: None,
            });
        }
        Err(Error::Busy)
    }

    pub(super) fn observe(&self, provider: moonkit_providers::Provider) -> Arc<dyn LlmProvider> {
        Arc::new(Observed {
            provider,
            host: self.host.clone(),
            revision: self.revision,
            retry_ms: self.retry_ms.clone(),
        })
    }

    pub(super) fn check(&self) -> Result<()> {
        self.host.load()?.check_probe(self.revision)
    }

    pub(super) fn record(&mut self, status: ProbeStatus) -> Result<()> {
        // The runner skips the remaining models after a 429. Count only
        // the actual request, before reporting progress to the client.
        if self.retry_at.is_some() {
            return Ok(());
        }
        if status != ProbeStatus::Limited {
            if self.previous.until_ms != 0 {
                fs::remove_file(&self.path)?;
                self.previous = Backoff::default();
            }
            return Ok(());
        }
        let delay_ms = self.previous.delay_ms.saturating_mul(2).clamp(1000, 30000);
        let wait = delay_ms
            .max(self.retry_ms.load(Ordering::Relaxed))
            .min(MAX_WAIT_MS);
        let backoff = Backoff {
            scope: Some(self.scope),
            until_ms: now_ms().saturating_add(wait),
            delay_ms,
        };
        let mut tmp = NamedTempFile::new_in(self.path.parent().ok_or(Error::Invalid)?)?;
        tmp.write_all(&serde_json::to_vec(&backoff)?)?;
        tmp.as_file().sync_all()?;
        tmp.persist(&self.path)?;
        self.retry_at = Some(backoff.until_ms);
        Ok(())
    }
}

/// ProbeStatus intentionally carries no HTTP metadata. Capture Retry-After
/// before the runner reduces the provider error to its availability verdict.
struct Observed {
    host: Host,
    revision: u64,
    provider: moonkit_providers::Provider,
    retry_ms: Arc<AtomicU64>,
}

#[async_trait::async_trait]
impl LlmProvider for Observed {
    fn id(&self) -> &str {
        self.provider.id()
    }

    fn name(&self) -> &str {
        self.provider.name()
    }

    fn probe_timeout(&self) -> Duration {
        self.provider.probe_timeout()
    }

    async fn probe(&self) -> llm::Result<()> {
        // Every model is a separate billable request. A user may revoke
        // the grant while another model is still in flight.
        let host = self.host.clone();
        let revision = self.revision;
        if !matches!(
            tokio::task::spawn_blocking(move || host.load()?.check_probe(revision)).await,
            Ok(Ok(()))
        ) {
            return Err(llm::Error::Cancelled);
        }
        let result = self.provider.probe().await;
        if let Err(llm::Error::RateLimited {
            retry_after: Some(delay),
        }) = &result
        {
            let ms = delay.as_millis().min(u128::from(MAX_WAIT_MS)) as u64;
            self.retry_ms.fetch_max(ms, Ordering::Relaxed);
        }
        result
    }

    async fn complete(
        &self,
        messages: &[llm::ChatMessage],
        tools: &[serde_json::Value],
    ) -> llm::Result<llm::CompletionResponse> {
        self.provider.complete(messages, tools).await
    }

    fn stream(&self, messages: Vec<llm::ChatMessage>) -> llm::EventStream<'_> {
        self.provider.stream(messages)
    }
}

#[cfg(test)]
mod tests;
