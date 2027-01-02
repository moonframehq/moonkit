//! Write-ahead evidence for approved actions outside the conversation.
//!
//! Before the first dispatch, publish a small private list and atomically
//! move the last good session from .json to .paused. Older workers cannot
//! unknowingly resume it. A completed batch publishes a new .json, which
//! wins even if the process exits before cleanup. Review instead moves
//! the old checkpoint back, without constructing a synthetic tool result.

use {
    crate::private_file,
    acp::v1 as wire,
    moonkit_llm::ToolCall,
    serde::{Deserialize, Serialize},
    std::{
        fs::{self, File},
        io::{Read, Write},
        path::{Path, PathBuf},
        sync::{Arc, Mutex},
    },
    tempfile::NamedTempFile,
};

use super::{Host, out, session::OpenMode};

const LIMIT: usize = 16 * 1024;
const MAX_ACTIONS: usize = 64;
pub(super) const UNAVAILABLE: &str = "Could not verify the private record of pending workspace changes. Check the workspace before retrying.";
pub(super) const UNCERTAIN: &str = "A tool was interrupted. Its effects are uncertain. Check the workspace before continuing. No actions were repeated.";

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Action {
    tool: String,
    path: Option<String>,
}

impl Action {
    fn from_call(call: &ToolCall) -> Option<Self> {
        let path = match call.name.as_str() {
            "write_file" | "edit_file" | "multi_edit" => {
                super::tools::path_arg(&call.name, &call.arguments).map(str::to_owned)
            },
            // External tools have no enforceable read-only guarantee.
            name if name.starts_with("mcp__") => None,
            _ => return None,
        };
        Some(Self {
            tool: call.name.clone(),
            path,
        })
    }
}

#[derive(Default)]
struct Batch {
    actions: Arc<[Action]>,
    // A dropped execution (e.g. a runner timeout) is not a known result.
    outstanding: usize,
}

// A cancelled spawn_blocking task may still be at the point of publication.
// Keep the session locked and prevent review until it has actually exited.
pub(super) struct Lease {
    _lock: Arc<File>,
}

/// A rename cannot be rolled back in memory. Stop serving requests if
/// its durability cannot be established, including during recovery.
#[derive(Default)]
pub(super) struct Durability {
    failed: std::sync::atomic::AtomicBool,
    #[cfg(test)]
    pub(super) fail_sync: bool,
}

impl Durability {
    pub(super) fn failed(&self) -> bool {
        self.failed.load(std::sync::atomic::Ordering::Acquire)
    }

    pub(super) fn fail(&self) {
        self.failed
            .store(true, std::sync::atomic::Ordering::Release);
    }

    fn flush(&self, path: &Path) -> std::io::Result<()> {
        #[cfg(test)]
        if self.fail_sync {
            return Err(std::io::Error::other("injected directory sync failure"));
        }
        super::journal::sync_parent(path)
    }

    #[cfg(test)]
    pub(super) fn failing() -> Self {
        Self {
            fail_sync: true,
            ..Self::default()
        }
    }

    pub(super) fn sync(&self, path: &Path) -> std::io::Result<()> {
        self.flush(path).inspect_err(|_| self.fail())
    }
}

pub(super) struct Effects {
    pub(super) durability: Arc<Durability>,
    normal: PathBuf,
    paused: PathBuf,
    marker: PathBuf,
    batch: Mutex<Batch>,
    lease: Arc<Lease>,
}

fn unavailable<T>(_: T) -> wire::Error {
    out::failure(UNAVAILABLE)
}

impl Effects {
    pub(super) fn open(path: &Path, lock: Arc<File>, mode: OpenMode) -> Result<Self, wire::Error> {
        let paused = path.with_extension("paused");
        let marker = path.with_extension("pending");
        let mut batch = Batch::default();
        if mode == OpenMode::Resume && !private_file::check_existing(path).map_err(unavailable)? {
            if !private_file::check_existing(&paused).map_err(unavailable)?
                || !private_file::check_existing(&marker).map_err(unavailable)?
            {
                return Err(unavailable(()));
            }
            let mut bytes = Vec::new();
            File::open(&marker)
                .map_err(unavailable)?
                .take((LIMIT + 1) as u64)
                .read_to_end(&mut bytes)
                .map_err(unavailable)?;
            if bytes.len() > LIMIT {
                return Err(unavailable(()));
            }
            batch.actions = serde_json::from_slice::<Vec<Action>>(&bytes)
                .map_err(unavailable)?
                .into();
            if batch.actions.is_empty() || batch.actions.len() > MAX_ACTIONS {
                return Err(unavailable(()));
            }
        }
        Ok(Self {
            normal: path.into(),
            durability: Default::default(),
            paused,
            marker,
            batch: Mutex::new(batch),
            lease: Arc::new(Lease { _lock: lock }),
        })
    }

    fn batch(&self) -> std::sync::MutexGuard<'_, Batch> {
        self.batch
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    pub(super) fn pending(&self) -> bool {
        !self.batch().actions.is_empty()
    }

    // Picker changes must not accidentally lift the recovery barrier.
    pub(super) fn current_path(&self) -> &Path {
        if self.pending() {
            &self.paused
        } else {
            &self.normal
        }
    }

    pub(super) async fn begin(
        &self,
        call: &ToolCall,
        revision: &super::routing::Revision,
    ) -> Result<Option<Arc<Lease>>, wire::Error> {
        let Some(action) = Action::from_call(call) else {
            return Ok(None);
        };
        self.publish(action, || revision.check()).await.map(Some)
    }

    async fn publish<F: Future<Output = moonkit_harness::Result<()>> + Send>(
        &self,
        action: Action,
        check: impl Fn() -> F + Send,
    ) -> Result<Arc<Lease>, wire::Error> {
        // Flush without holding the batch lock. If a peer published while
        // we were staging, rebuild the marker from its new action list.
        loop {
            let previous = self.batch().actions.clone();
            let mut actions = previous.to_vec();
            if actions.len() >= MAX_ACTIONS {
                return Err(unavailable(()));
            }
            actions.push(action.clone());
            let bytes = serde_json::to_vec(&actions).map_err(unavailable)?;
            if bytes.len() > LIMIT {
                return Err(unavailable(()));
            }
            let dir = self
                .normal
                .parent()
                .ok_or_else(|| unavailable(()))?
                .to_owned();
            let file = tokio::task::spawn_blocking(move || -> std::io::Result<NamedTempFile> {
                let mut file = NamedTempFile::new_in(dir)?;
                file.write_all(&bytes)?;
                file.as_file().sync_all()?;
                Ok(file)
            })
            .await
            .map_err(unavailable)?
            .map_err(unavailable)?;
            check()
                .await
                .map_err(|_| out::failure(super::routing::CHANGED))?;

            // No await between the final revision check and arming the action.
            // The previous dispatch could have returned while we were flushing.
            let mut batch = self.batch();
            if !Arc::ptr_eq(&previous, &batch.actions) {
                continue;
            }
            file.persist(&self.marker).map_err(unavailable)?;
            if actions.len() == 1 {
                fs::rename(&self.normal, &self.paused).map_err(unavailable)?;
            }
            batch.actions = actions.into();
            // Arm in memory before syncing so a sync failure leaves the
            // barrier active in this worker too. No tool may run on failure.
            batch.outstanding += 1;
            super::journal::sync_parent(&self.marker).map_err(unavailable)?;
            return Ok(self.lease.clone());
        }
    }

    pub(super) fn returned(&self) {
        self.batch().outstanding -= 1;
    }

    pub(super) fn can_checkpoint(&self) -> bool {
        self.batch().outstanding == 0 && Arc::strong_count(&self.lease) == 1
    }

    // A crash just after publishing .json can leave the preceding history
    // behind. Clean up only after the main checkpoint has been verified.
    pub(super) fn remove_stale(&self) {
        if self.pending() {
            return;
        }
        for path in [&self.marker, &self.paused] {
            if private_file::check_existing(path).unwrap_or(false) {
                let _ = fs::remove_file(path);
            }
        }
    }

    pub(super) fn checkpointed(&self) {
        let mut batch = self.batch();
        if !batch.actions.is_empty() {
            *batch = Batch::default();
            let _ = fs::remove_file(&self.paused);
            let _ = fs::remove_file(&self.marker);
        }
    }

    pub(super) fn warning(&self) -> Option<String> {
        let batch = self.batch();
        if batch.actions.is_empty() {
            return None;
        }
        let mut text = format!("{UNCERTAIN}\nThese approved actions may have run.");
        for action in batch.actions.iter() {
            text.push_str("\n• ");
            text.push_str(&action.tool);
            if let Some(path) = &action.path {
                text.push(' ');
                text.push_str(&serde_json::Value::from(path.as_str()).to_string());
            }
        }
        Some(text)
    }

    pub(super) async fn review(&self, host: &Host<'_>) -> Result<(), wire::Error> {
        let Some(mut question) = self.warning() else {
            return Ok(());
        };
        if self.batch.is_poisoned() {
            return Err(unavailable(()));
        }
        if Arc::strong_count(&self.lease) != 1 {
            return Err(out::failure(
                "An interrupted tool is still stopping. Wait for it to finish, then review the workspace.",
            ));
        }
        question.push_str("\nAfter checking the effects, continue with the new message? This does not retry or approve any tool.");
        if !host.review_effects(question).await {
            return Err(out::failure("Recovery paused. No message was sent."));
        }
        self.acknowledge()
    }

    fn acknowledge(&self) -> Result<(), wire::Error> {
        fs::rename(&self.paused, &self.normal).map_err(unavailable)?;
        self.durability.sync(&self.normal).map_err(unavailable)?;
        self.checkpointed();
        Ok(())
    }
}

#[cfg(test)]
mod tests;
