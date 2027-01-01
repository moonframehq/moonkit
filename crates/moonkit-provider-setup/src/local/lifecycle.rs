//! Local inference belongs to the host process shared by all of its workers.
//! State is sampled from the same backend instance used for inference.

use std::{collections::HashMap, num::NonZeroU64, path::Path};

use {
    async_trait::async_trait,
    moonkit_providers::local::{MLX_MODELS, MODEL_REGISTRY},
    tokio::sync::Semaphore,
};

use {
    super::{
        Backend, DownloadProgress, HubTransport, LocalLlmConfig, LocalModelEntry, MemoryTier,
        ModelCache, Source, hub::cancellable,
    },
    crate::{CancellationToken, Error, Result},
};

/// Report usable backends, including platform and runtime availability.
/// For example, report MLX only on Apple Silicon with the runtime installed.
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Deserialize, serde::Serialize)]
pub struct Hardware {
    pub total_ram_gb: u32,
    pub gguf_available: bool,
    pub mlx_available: bool,
}

impl Hardware {
    #[must_use]
    pub fn recommended_backend(&self) -> Option<Backend> {
        if self.mlx_available {
            return Some(Backend::Mlx);
        }
        self.gguf_available.then_some(Backend::Gguf)
    }

    fn available(&self, backend: Backend) -> bool {
        match backend {
            Backend::Gguf => self.gguf_available,
            Backend::Mlx => self.mlx_available,
        }
    }

    /// Use the Moltis tier and backend preference, also checking actual RAM
    /// for machines smaller than the first tier and larger than 32 GiB.
    pub fn suggested(&self, backend: Backend) -> Option<&'static str> {
        if !self.available(backend) {
            return None;
        }
        let unified = MODEL_REGISTRY
            .iter()
            .filter(|m| backend == Backend::Gguf || m.has_mlx())
            .map(|m| (m.id, backend, m.min_ram_gb));
        let legacy = MLX_MODELS
            .iter()
            .map(|m| (m.id, Backend::Mlx, m.min_ram_gb));
        MemoryTier::for_ram_gb(self.total_ram_gb).suggested(
            backend,
            legacy
                .chain(unified)
                .filter(|(_, _, gb)| *gb <= self.total_ram_gb),
        )
    }

    pub fn validate(&self, entry: &LocalModelEntry) -> Result<()> {
        if !self.available(entry.backend()) {
            return Err(Error::BackendUnavailable);
        }
        if matches!(entry.source, Source::Registry(_)) {
            let (_, required_gb) = entry.registry_source()?;
            if required_gb > self.total_ram_gb {
                return Err(Error::InsufficientMemory {
                    required_gb,
                    total_gb: self.total_ram_gb,
                });
            }
        }
        Ok(())
    }
}

/// State from the inference service. Active models cannot be evicted.
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Deserialize, serde::Serialize)]
pub enum ModelState {
    Unloaded,
    Active {
        memory_bytes: u64,
    },
    Idle {
        memory_bytes: u64,
        last_activity: NonZeroU64,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum UnloadReason {
    Manual,
    /// Recheck the timestamp and that no requests are active atomically
    /// with releasing the model. Return false if activity has changed.
    Idle {
        last_activity: NonZeroU64,
    },
}

/// Implement against the profile's shared model registry. Callbacks must be
/// nonblocking, serialize operations with inference and protect active leases.
/// Loading must be safe to cancel by dropping the future. Only publish the
/// loaded backend on success. Removing unregisters and releases the model
/// atomically without deleting files. Never execute code from model sources.
#[async_trait]
pub trait LocalModelHost: Send + Sync {
    async fn hardware(&self) -> Result<Hardware>;
    async fn state(&self, id: &str) -> Result<ModelState>;
    async fn load(
        &self,
        entry: &LocalModelEntry,
        path: &Path,
        cancel: &CancellationToken,
    ) -> Result<()>;
    async fn unload(&self, id: &str, reason: UnloadReason) -> Result<bool>;
    async fn remove(&self, id: &str) -> Result<()>;
}

/// One manager per profile. Persist the updated config after a successful
/// edit. Time and scheduling are supplied by the host, with no polling task.
pub struct ModelLifecycleManager<H> {
    host: H,
    config: LocalLlmConfig,
    loads: HashMap<String, Semaphore>,
    global_timeout_secs: Option<u64>,
}

impl<H: LocalModelHost> ModelLifecycleManager<H> {
    pub fn new(host: H, config: LocalLlmConfig, global_timeout_secs: Option<u64>) -> Result<Self> {
        let mut loads = HashMap::new();
        for entry in &config.models {
            if loads
                .insert(entry.id().to_owned(), Semaphore::new(1))
                .is_some()
            {
                return Err(Error::InvalidLocalModel);
            }
        }
        Ok(Self {
            host,
            loads,
            config,
            global_timeout_secs,
        })
    }

    pub fn config(&self) -> &LocalLlmConfig {
        &self.config
    }

    fn entry(&self, id: &str) -> Result<&LocalModelEntry> {
        self.config
            .models
            .iter()
            .find(|entry| entry.id() == id)
            .ok_or(Error::UnknownLocalModel)
    }

    /// Configure a new ID. Remove an old registration before rebinding it.
    pub async fn register(&mut self, entry: LocalModelEntry) -> Result<()> {
        if self.loads.contains_key(entry.id()) {
            return Err(Error::InvalidLocalModel);
        }
        self.host.hardware().await?.validate(&entry)?;
        self.loads.insert(entry.id().into(), Semaphore::new(1));
        self.config.models.push(entry);
        Ok(())
    }

    pub fn set_timeout(&mut self, id: &str, seconds: Option<u64>) -> Result<()> {
        let entry = self
            .config
            .models
            .iter_mut()
            .find(|entry| entry.id() == id)
            .ok_or(Error::UnknownLocalModel)?;
        entry.idle_timeout_secs = seconds;
        Ok(())
    }

    pub async fn model_states(&self) -> Result<Vec<(String, ModelState)>> {
        let mut states = Vec::with_capacity(self.config.models.len());
        for entry in &self.config.models {
            states.push((entry.id().into(), self.host.state(entry.id()).await?));
        }
        Ok(states)
    }

    /// Check capabilities and the cache before asking the host to load.
    /// Returns false for an already resident model.
    pub async fn load_model(
        &self,
        id: &str,
        cache: &ModelCache,
        hub: &impl HubTransport,
        cancel: &CancellationToken,
        progress: impl FnMut(DownloadProgress),
    ) -> Result<bool> {
        let entry = self.entry(id)?;
        let gate = self.loads.get(id).ok_or(Error::UnknownLocalModel)?;
        let _permit = cancellable(cancel, async {
            gate.acquire().await.map_err(|_| Error::Cancelled)
        })
        .await?;
        if cancellable(cancel, self.host.state(id)).await? != ModelState::Unloaded {
            return Ok(false);
        }
        cancellable(cancel, self.host.hardware())
            .await?
            .validate(entry)?;
        let weights = cache.ensure_cached(entry, hub, cancel, progress).await?;
        cancellable(cancel, self.host.load(entry, &weights.path, cancel)).await?;
        Ok(true)
    }

    pub async fn unload_model(&self, id: &str) -> Result<bool> {
        self.entry(id)?;
        self.host.unload(id, UnloadReason::Manual).await
    }

    pub async fn remove_model(&mut self, id: &str) -> Result<()> {
        self.entry(id)?;
        self.host.remove(id).await?;
        self.loads.remove(id);
        self.config.remove_model(id);
        Ok(())
    }

    /// Earliest idle deadline for a one-shot host timer. Recompute after
    /// activity or a configuration change. None means no timer is required.
    pub async fn next_idle_deadline(&self) -> Result<Option<u64>> {
        let mut next = None;
        for entry in &self.config.models {
            let Some((_, deadline)) = self.deadline(entry).await? else {
                continue;
            };
            next = Some(next.map_or(deadline, |old: u64| old.min(deadline)));
        }
        Ok(next)
    }

    async fn deadline(&self, entry: &LocalModelEntry) -> Result<Option<(NonZeroU64, u64)>> {
        if entry
            .idle_timeout_secs
            .or(self.global_timeout_secs)
            .unwrap_or_default()
            == 0
        {
            return Ok(None);
        }
        let ModelState::Idle { last_activity, .. } = self.host.state(entry.id()).await? else {
            return Ok(None);
        };
        Ok(entry
            .unload_after(self.global_timeout_secs, last_activity)
            .map(|deadline| (last_activity, deadline)))
    }

    /// Return only the models actually released, skipping new activity.
    pub async fn check_idle_models(&self, now_secs: u64) -> Result<Vec<String>> {
        let mut released = Vec::new();
        for entry in &self.config.models {
            let Some((last_activity, deadline)) = self.deadline(entry).await? else {
                continue;
            };
            if now_secs < deadline {
                continue;
            }
            if self
                .host
                .unload(entry.id(), UnloadReason::Idle { last_activity })
                .await?
            {
                released.push(entry.id().into());
            }
        }
        Ok(released)
    }
}
