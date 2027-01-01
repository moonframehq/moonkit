use {
    crate::{
        Error, LocalLlmConfig, LocalLlmProvider,
        provider::{Clock, ModelLease, now},
    },
    moonkit_provider_setup::{
        CancellationToken, Error as SetupError, Result,
        local::{Hardware, LocalModelEntry, LocalModelHost, ModelState, UnloadReason},
    },
    std::{
        collections::HashMap,
        num::NonZeroU64,
        path::{Path, PathBuf},
        sync::{Arc, Mutex, MutexGuard},
    },
    tokio::sync::Semaphore,
};

/// A profile's shared registry. Pass a clone to the lifecycle manager.
/// Model transitions are serialized independently of access for inference.
#[derive(Clone)]
pub struct LocalHost(Arc<Registry>);

struct Resident {
    entry: LocalModelEntry,
    path: PathBuf,
    model: LocalLlmProvider,
}

struct Registry {
    models: Mutex<HashMap<String, Resident>>,
    transition: Semaphore,
    clock: Clock,
}

fn setup(error: Error) -> SetupError {
    match error {
        Error::BackendUnavailable(_) | Error::GpuUnavailable => SetupError::BackendUnavailable,
        Error::Busy
        | Error::InvalidConfig
        | Error::ImageUnsupported
        | Error::Worker(_)
        | Error::WorkerStopped
        | Error::Load(_) => SetupError::LocalHost(Box::new(error)),
    }
}

impl Default for LocalHost {
    fn default() -> Self {
        Self::with_clock(now)
    }
}

impl LocalHost {
    /// Supply Unix seconds on each completed or cancelled request.
    #[must_use]
    pub fn with_clock(clock: impl Fn() -> NonZeroU64 + Send + Sync + 'static) -> Self {
        Self(Arc::new(Registry {
            models: Mutex::default(),
            transition: Semaphore::new(1),
            clock: Clock::new(clock),
        }))
    }

    fn models(&self) -> MutexGuard<'_, HashMap<String, Resident>> {
        self.0
            .models
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// Returns a handle to the same weights. Unload revokes existing handles.
    #[must_use]
    pub fn provider(&self, id: &str) -> Option<LocalLlmProvider> {
        self.models()
            .get(id)
            .map(|resident| &resident.model)
            .filter(|p| p.is_loaded())
            .cloned()
    }

    /// Reserve the model before handing a request to a different task.
    /// Unload and idle eviction fail until the reservation is dropped.
    /// Returns a busy error if the same ID names a different live registration.
    pub fn checkout(&self, entry: &LocalModelEntry) -> Result<Option<ModelLease>> {
        let models = self.models();
        let Some(resident) = models.get(entry.id()) else {
            return Ok(None);
        };
        if !resident.entry.same_load_config(entry) && resident.model.is_loaded() {
            return Err(setup(Error::Busy));
        }
        Ok(resident.model.reserve())
    }

    /// Wake the profile scheduler after the final lease releases. Notifications
    /// coalesce, so recompute the earliest deadline over all models.
    pub async fn idle_changed(&self) {
        self.0.clock.idle.notified().await;
    }

    async fn transition(&self) -> Result<tokio::sync::SemaphorePermit<'_>> {
        self.0
            .transition
            .acquire()
            .await
            .map_err(|_| setup(Error::WorkerStopped))
    }

    async fn stop(&self, id: &str, last: Option<NonZeroU64>) -> Result<bool> {
        let _permit = self.transition().await?;
        let model = self.models().get(id).map(|resident| resident.model.clone());
        let Some(model) = model else {
            return Ok(false);
        };
        if !model.stop(last).await && model.is_loaded() {
            return Ok(false);
        }
        self.models().remove(id);
        Ok(true)
    }
}

#[async_trait::async_trait]
impl LocalModelHost for LocalHost {
    async fn hardware(&self) -> Result<Hardware> {
        crate::host::detect_hardware().await.map_err(setup)
    }

    async fn state(&self, id: &str) -> Result<ModelState> {
        Ok(self
            .models()
            .get(id)
            .map_or(ModelState::Unloaded, |resident| resident.model.state()))
    }

    async fn load(
        &self,
        entry: &LocalModelEntry,
        path: &Path,
        cancel: &CancellationToken,
    ) -> Result<()> {
        let _permit = tokio::select! {
            biased;
            ()=cancel.cancelled()=>return Err(SetupError::Cancelled),
            permit=self.transition()=>permit?,
        };
        if let Some(resident) = self.models().get(entry.id())
            && resident.model.is_loaded()
        {
            if !resident.entry.same_load_config(entry) || resident.path != path {
                return Err(setup(Error::Busy));
            }
            return Ok(());
        }
        let mut config = LocalLlmConfig::new(entry.id(), path, entry.backend());
        config.gpu_layers = entry.gpu_layers;
        let model = tokio::select! {
            biased;
            ()=cancel.cancelled()=>return Err(SetupError::Cancelled),
            result=LocalLlmProvider::load(config,self.0.clock.clone())=>result.map_err(setup)?,
        };
        if cancel.is_cancelled() {
            return Err(SetupError::Cancelled);
        }
        self.models().insert(entry.id().to_owned(), Resident {
            entry: entry.clone(),
            path: path.to_owned(),
            model,
        });
        Ok(())
    }

    async fn unload(&self, id: &str, reason: UnloadReason) -> Result<bool> {
        let last = match reason {
            UnloadReason::Manual => None,
            UnloadReason::Idle { last_activity } => Some(last_activity),
        };
        self.stop(id, last).await
    }

    async fn remove(&self, id: &str) -> Result<()> {
        if !self.stop(id, None).await? && self.provider(id).is_some() {
            return Err(setup(Error::Busy));
        }
        Ok(())
    }
}
