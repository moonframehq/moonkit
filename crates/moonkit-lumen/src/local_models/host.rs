mod download;
mod session;

use std::{
    path::{Path, PathBuf},
    sync::Arc,
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use {
    moonkit_llm::LlmProvider,
    moonkit_local::{LocalHost, ModelLease},
    moonkit_provider_setup::{
        CancellationToken,
        local::{
            LocalLlmConfig, LocalModelEntry, LocalModelHost, ModelCache, ModelLifecycleManager,
            ModelState,
        },
    },
    tokio::{
        net::{UnixStream, unix::OwnedWriteHalf},
        sync::{Mutex, RwLock, RwLockWriteGuard, Semaphore, SemaphorePermit},
    },
};

use super::{
    Error, Failure, Hardware, Operation, Profile, Result, Status, validate,
    wire::{Action, Reply},
};

const DEFAULT_IDLE_SECS: u64 = 300;
const MAX_RESIDENT: usize = 2;

#[derive(Clone)]
pub(super) struct Service(Arc<State>);

struct State {
    profile: Profile,
    root: PathBuf,
    cache: ModelCache,
    host: LocalHost,
    manager: RwLock<ModelLifecycleManager<LocalHost>>,
    transitions: Semaphore,
    downloads: Semaphore,
    hardware: HardwareCache,
}

// Each management action refreshes hardware once. The ensuing read-only
// inspections need only cache and residency state, never a fresh MLX probe.
#[derive(Default)]
struct HardwareCache(Mutex<Option<Hardware>>);

impl HardwareCache {
    async fn for_operation(
        &self,
        op: &Operation,
        probe: impl AsyncFnOnce() -> Result<Hardware>,
    ) -> Result<Hardware> {
        let mut cached = self.0.lock().await;
        if let Operation::Inspect(_) = op
            && let Some(hardware) = *cached
        {
            return Ok(hardware);
        }
        let hardware = probe().await?;
        *cached = Some(hardware);
        Ok(hardware)
    }
}

// An old worker may have re-registered the previous settings while their
// replacement was being saved. Removal checks live leases atomically.
async fn reconcile(
    manager: &mut ModelLifecycleManager<LocalHost>,
    entry: &LocalModelEntry,
) -> Result<()> {
    let id = entry.id();
    let Some(stored) = manager.config().models.iter().find(|m| m.id() == id) else {
        return Ok(());
    };
    if !stored.same_load_config(entry) {
        manager.remove_model(id).await?;
    } else if stored.idle_timeout_secs != entry.idle_timeout_secs {
        manager.set_timeout(id, entry.idle_timeout_secs)?;
    }
    Ok(())
}

fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}

impl Service {
    pub(super) async fn new(profile: Profile, path: &Path) -> Result<Self> {
        let host = LocalHost::default();
        let manager = ModelLifecycleManager::new(
            host.clone(),
            LocalLlmConfig::default(),
            Some(DEFAULT_IDLE_SECS),
        )?;
        Ok(Self(Arc::new(State {
            profile,
            root: path.to_owned(),
            cache: ModelCache::open(path).await?,
            host,
            manager: RwLock::new(manager),
            transitions: Semaphore::new(1),
            downloads: Semaphore::new(1),
            hardware: HardwareCache::default(),
        })))
    }

    pub(super) async fn changed(&self) {
        self.0.host.idle_changed().await
    }

    pub(super) async fn next_deadline(&self) -> Result<Option<Duration>> {
        // A load owns the transition lock, never block the accept loop on it.
        // Its task completion will recompute the next one-shot timeout.
        let Ok(manager) = self.0.manager.try_write() else {
            return Ok(None);
        };
        Ok(manager
            .next_idle_deadline()
            .await?
            .map(|deadline| Duration::from_secs(deadline.saturating_sub(now()).min(315_576_000))))
    }

    pub(super) async fn vacant(&self) -> Result<bool> {
        let states = self.0.manager.read().await.model_states().await?;
        Ok(states
            .into_iter()
            .all(|(_, state)| state == ModelState::Unloaded))
    }

    pub(super) async fn evict(&self) -> Result<()> {
        if let Ok(manager) = self.0.manager.try_write() {
            manager.check_idle_models(now()).await?;
        }
        Ok(())
    }

    pub(super) async fn handle(&self, socket: UnixStream) -> Result<()> {
        session::handle(
            socket,
            self.0.profile,
            async |action, tx, cancel| match action {
                Action::Manage(op) => Ok(Reply::Status(self.manage(op, tx, cancel).await?)),
                Action::Prepare(entry) => {
                    let model = self.load(&entry, cancel).await?;
                    let context = std::num::NonZeroU32::new(model.context_window())
                        .ok_or(Failure::Backend)?;
                    Ok(Reply::Context(context))
                },
                Action::Stream(prompt) => {
                    let model = self.load(&prompt.entry, cancel).await?;
                    session::stream(&*model, prompt, tx).await
                },
                Action::Complete(prompt) => {
                    let model = self.load(&prompt.entry, cancel).await?;
                    model
                        .complete(&prompt.messages, &prompt.tools)
                        .await
                        .map(Reply::Complete)
                        .map_err(|e| session::inference_error(e).into())
                },
            },
        )
        .await
    }

    // Tokio queues new readers behind a waiting writer. Keep competing
    // loads and removals outside that queue through the entire load, even
    // after downgrading to a read guard so warm checkouts can proceed.
    async fn transition(
        &self,
    ) -> Result<(
        SemaphorePermit<'_>,
        RwLockWriteGuard<'_, ModelLifecycleManager<LocalHost>>,
    )> {
        let permit = self
            .0
            .transitions
            .acquire()
            .await
            .map_err(|_| Failure::Busy)?;
        Ok((permit, self.0.manager.write().await))
    }

    async fn load(
        &self,
        entry: &LocalModelEntry,
        cancel: &CancellationToken,
    ) -> Result<ModelLease> {
        validate(entry)?;
        let id = entry.id();
        // Warm requests for matching registrations can proceed while a
        // different model's weights are loading under a shared guard.
        if let Ok(manager) = self.0.manager.try_read()
            && manager.config().models.contains(entry)
            && let Some(lease) = self.0.host.checkout(entry)?
        {
            return Ok(lease);
        }
        let (_transition, mut manager) = self.transition().await?;
        reconcile(&mut manager, entry).await?;
        if let Some(lease) = self.0.host.checkout(entry)? {
            return Ok(lease);
        }
        if self.0.cache.cached_path(entry).await?.is_none() {
            return Err(Failure::Missing.into());
        }
        // Bound native workers and discard inert registrations, including
        // any left by cancelled or failed loads.
        let mut resident = 0;
        for (old, state) in manager.model_states().await? {
            if state == ModelState::Unloaded {
                manager.remove_model(&old).await?;
            } else {
                resident += 1;
            }
        }
        if resident >= MAX_RESIDENT {
            return Err(Failure::Busy.into());
        }
        manager.register(entry.clone()).await?;
        let manager = RwLockWriteGuard::downgrade(manager);
        manager
            .load_model(id, &self.0.cache, &download::Offline, cancel, |_| {})
            .await?;
        self.0.host.checkout(entry)?.ok_or(Failure::Backend.into())
    }

    async fn manage(
        &self,
        op: Operation,
        tx: &mut OwnedWriteHalf,
        cancel: &CancellationToken,
    ) -> Result<Status> {
        let hardware = self
            .0
            .hardware
            .for_operation(&op, async || Ok(self.0.host.hardware().await?))
            .await?;
        let entry = match &op {
            Operation::Hardware => {
                return Ok(Status {
                    hardware,
                    cached: false,
                    state: ModelState::Unloaded,
                });
            },
            Operation::Inspect(m)
            | Operation::Download(m)
            | Operation::Load(m)
            | Operation::Unload(m)
            | Operation::Remove(m) => m,
        };
        validate(entry)?;
        let id = entry.id();
        match &op {
            Operation::Download(_) => {
                hardware.validate(entry)?;
                let _permit = self.0.downloads.try_acquire().map_err(|_| Failure::Busy)?;
                download::transfer(&self.0.root, &self.0.cache, entry, tx, cancel).await?;
            },
            Operation::Load(_) => {
                drop(self.load(entry, cancel).await?);
            },
            Operation::Unload(_) | Operation::Remove(_) => {
                let (_transition, mut manager) = self.transition().await?;
                reconcile(&mut manager, entry).await?;
                if manager.config().models.iter().any(|m| m.id() == id) {
                    if matches!(op, Operation::Remove(_)) {
                        manager.remove_model(id).await?;
                    } else if !manager.unload_model(id).await? && self.0.host.provider(id).is_some()
                    {
                        return Err(Failure::Busy.into());
                    }
                }
            },
            Operation::Inspect(_) | Operation::Hardware => {},
        }
        let cached = self.0.cache.cached_path(entry).await;
        // An invalid cache must not prevent removing a saved registration.
        let cached = match cached {
            Err(_) if matches!(op, Operation::Remove(_) | Operation::Unload(_)) => false,
            other => other?.is_some(),
        };
        Ok(Status {
            hardware,
            cached,
            state: self.0.host.state(id).await?,
        })
    }
}

#[cfg(test)]
mod tests;
