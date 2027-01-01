//! Availability checks adapted from Moltis chat/src/models.rs. Dropping a
//! batch drops the in-flight requests. No detached task can commit results.

use std::{
    collections::HashMap,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};

use {
    futures_util::{StreamExt, stream::FuturesUnordered},
    moonkit_llm::{Error as ModelError, LlmProvider},
    tokio::{
        sync::{Mutex, Semaphore},
        time::{Instant, timeout},
    },
    tokio_util::sync::CancellationToken,
};

use crate::{Error, Result};

#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
pub enum ProbeFailure {
    #[error("Sign in again or update the API key")]
    Authentication,
    #[error("The account cannot access this model")]
    PermissionDenied,
    #[error("Unknown model")]
    ModelNotFound,
    #[error("Model probe timed out")]
    Timeout,
    #[error("The provider could not complete the test request")]
    RequestFailed,
}

/// Only definitive failures belong in the unsupported set. Transient errors
/// must never silently disable a user's model.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ProbeStatus {
    Supported,
    Unsupported { reason: ProbeFailure },
    Limited,
    Unavailable { reason: ProbeFailure },
}

/// Send an actual test request. Obtain the user's billing consent first.
pub async fn probe_model(
    provider: &dyn LlmProvider,
    cancel: &CancellationToken,
) -> Result<ProbeStatus> {
    tokio::select! {
        biased;
        () = cancel.cancelled() => Err(Error::Cancelled),
        result = attempt(provider) => result.map(|(status, _)| status),
    }
}

async fn attempt(provider: &dyn LlmProvider) -> Result<(ProbeStatus, Option<Duration>)> {
    use {
        ProbeFailure::{Authentication, ModelNotFound, PermissionDenied, RequestFailed, Timeout},
        ProbeStatus::{Limited, Supported, Unavailable, Unsupported},
    };
    // Listing a model alone is not proof the account can use it.
    let status = match timeout(provider.probe_timeout(), provider.probe()).await {
        Ok(Ok(())) => Supported,
        Err(_) | Ok(Err(ModelError::Timeout | ModelError::Http { status: 408 | 504 })) => {
            Unavailable { reason: Timeout }
        },
        Ok(Err(ModelError::Cancelled)) => return Err(Error::Cancelled),
        Ok(Err(ModelError::RateLimited { retry_after })) => return Ok((Limited, retry_after)),
        Ok(Err(ModelError::QuotaExceeded | ModelError::Http { status: 402 | 429 })) => Limited,
        Ok(Err(ModelError::ModelNotFound | ModelError::Http { status: 404 })) => Unsupported {
            reason: ModelNotFound,
        },
        Ok(Err(ModelError::PermissionDenied | ModelError::Http { status: 403 })) => Unsupported {
            reason: PermissionDenied,
        },
        Ok(Err(ModelError::Authentication | ModelError::Http { status: 401 })) => Unavailable {
            reason: Authentication,
        },
        Ok(Err(_)) => Unavailable {
            reason: RequestFailed,
        },
    };
    Ok((status, None))
}

pub struct ProbeTarget {
    /// Host-scoped instance ID. Distinct endpoints may offer identical models.
    pub instance: String,
    pub model: String,
    pub provider: Arc<dyn LlmProvider>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ProbeOutcome {
    pub instance: String,
    pub model: String,
    pub status: ProbeStatus,
}

#[derive(Debug)]
pub struct ProbeProgress {
    pub completed: usize,
    pub total: usize,
    pub outcome: ProbeOutcome,
}

struct Backoff {
    delay: Duration,
    until: Instant,
}

struct Instance {
    permits: Semaphore,
    backoff: Mutex<Option<Backoff>>,
}

impl Instance {
    async fn limited(&self) -> bool {
        self.backoff
            .lock()
            .await
            .as_ref()
            .is_some_and(|state| state.until > Instant::now())
    }

    async fn record(&self, status: ProbeStatus, retry_after: Option<Duration>) {
        let mut state = self.backoff.lock().await;
        if status != ProbeStatus::Limited {
            // Do not clear a newer 429 from a concurrent request.
            if state.as_ref().is_some_and(|s| s.until <= Instant::now()) {
                *state = None;
            }
            return;
        }
        let delay = state
            .as_ref()
            .map_or(Duration::from_secs(1), |s| s.delay * 2)
            .min(Duration::from_secs(30));
        let wait = delay
            .max(retry_after.unwrap_or_default())
            .min(Duration::from_secs(86400));
        let until = Instant::now() + wait;
        *state = Some(Backoff {
            delay,
            until: state.as_ref().map_or(until, |s| s.until.max(until)),
        });
    }
}

/// Share one runner within a profile. Concurrent batches share both limits
/// and the per-instance rate limit cooldown.
pub struct ProbeRunner {
    global: Semaphore,
    parallel_per_provider: usize,
    instances: Mutex<HashMap<String, Arc<Instance>>>,
}

impl Default for ProbeRunner {
    fn default() -> Self {
        Self::new(8, 1)
    }
}

impl ProbeRunner {
    #[must_use]
    pub fn new(max_parallel: usize, max_parallel_per_provider: usize) -> Self {
        Self {
            global: Semaphore::new(max_parallel.clamp(1, 32)),
            parallel_per_provider: max_parallel_per_provider.clamp(1, 8),
            instances: Mutex::default(),
        }
    }

    async fn single(
        &self,
        target: ProbeTarget,
        stopped: Arc<AtomicBool>,
        cancel: &CancellationToken,
    ) -> Result<ProbeOutcome> {
        let ProbeTarget {
            instance,
            model,
            provider,
        } = target;
        let gate = self
            .instances
            .lock()
            .await
            .entry(instance.clone())
            .or_insert_with(|| {
                Arc::new(Instance {
                    permits: Semaphore::new(self.parallel_per_provider),
                    backoff: Mutex::default(),
                })
            })
            .clone();
        let _instance = gate.permits.acquire().await.map_err(|_| Error::Cancelled)?;
        let _global = self.global.acquire().await.map_err(|_| Error::Cancelled)?;
        if stopped.load(Ordering::Relaxed) || gate.limited().await {
            stopped.store(true, Ordering::Relaxed);
            return Ok(ProbeOutcome {
                instance,
                model,
                status: ProbeStatus::Limited,
            });
        }
        if cancel.is_cancelled() {
            return Err(Error::Cancelled);
        }
        let (status, retry_after) = attempt(provider.as_ref()).await?;
        if status == ProbeStatus::Limited {
            stopped.store(true, Ordering::Relaxed);
        }
        gate.record(status, retry_after).await;
        Ok(ProbeOutcome {
            instance,
            model,
            status,
        })
    }

    /// Emit completion-order progress, returning results in the same order.
    /// Commit only the final vector after validating the profile revision.
    pub async fn run(
        &self,
        targets: Vec<ProbeTarget>,
        cancel: &CancellationToken,
        mut progress: impl FnMut(ProbeProgress),
    ) -> Result<Vec<ProbeOutcome>> {
        let total = targets.len();
        // A slow progress sink or busy global queue can outlive Retry-After.
        // Stop this batch for that instance even after the cooldown expires.
        // Other instances and a later, separately authorized batch can proceed.
        let mut stopped = HashMap::<String, Arc<AtomicBool>>::new();
        let mut pending: FuturesUnordered<_> = targets
            .into_iter()
            .map(|target| {
                let stop = stopped.entry(target.instance.clone()).or_default().clone();
                self.single(target, stop, cancel)
            })
            .collect();
        let mut done = Vec::with_capacity(total);
        loop {
            let next = tokio::select! {
                biased;
                () = cancel.cancelled() => return Err(Error::Cancelled),
                next = pending.next() => next,
            };
            if cancel.is_cancelled() {
                return Err(Error::Cancelled);
            }
            let Some(outcome) = next else {
                return Ok(done);
            };
            let outcome = outcome?;
            progress(ProbeProgress {
                completed: done.len() + 1,
                total,
                outcome: outcome.clone(),
            });
            done.push(outcome);
        }
    }
}
