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

use super::{Host, out};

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
    actions: Vec<Action>,
    // A dropped execution (e.g. a runner timeout) is not a known result.
    outstanding: usize,
}

// A cancelled spawn_blocking task may still be at the point of publication.
// Keep the session locked and prevent review until it has actually exited.
pub(super) struct Lease {
    _lock: Arc<File>,
}

pub(super) struct Effects {
    normal: PathBuf,
    paused: PathBuf,
    marker: PathBuf,
    batch: Mutex<Batch>,
    publishing: tokio::sync::Mutex<()>,
    lease: Arc<Lease>,
}

fn unavailable<T>(_: T) -> wire::Error {
    out::failure(UNAVAILABLE)
}

impl Effects {
    pub(super) fn open(path: &Path, lock: Arc<File>, load: bool) -> Result<Self, wire::Error> {
        let paused = path.with_extension("paused");
        let marker = path.with_extension("pending");
        let mut batch = Batch::default();
        if load && !private_file::check_existing(path).map_err(unavailable)? {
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
            batch.actions = serde_json::from_slice(&bytes).map_err(unavailable)?;
            if batch.actions.is_empty() || batch.actions.len() > MAX_ACTIONS {
                return Err(unavailable(()));
            }
        }
        Ok(Self {
            normal: path.into(),
            paused,
            marker,
            batch: Mutex::new(batch),
            publishing: tokio::sync::Mutex::new(()),
            lease: Arc::new(Lease { _lock: lock }),
        })
    }

    pub(super) fn pending(&self) -> bool {
        self.batch.lock().map_or(true, |b| !b.actions.is_empty())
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
        // Only publication is serialized. File operations run in parallel.
        // Cancellation during the slow flush can only drop an unpublished
        // temporary file. No detached task can arm a later session.
        let _publishing = self.publishing.lock().await;
        let mut actions = self.batch.lock().map_err(unavailable)?.actions.clone();
        if actions.len() >= MAX_ACTIONS {
            return Err(unavailable(()));
        }
        actions.push(action);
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
        revision
            .check()
            .await
            .map_err(|_| out::failure(super::routing::CHANGED))?;

        // No await between the final revision check and arming the action.
        // The previous dispatch could have returned while we were flushing.
        let mut batch = self.batch.lock().map_err(unavailable)?;
        file.persist(&self.marker).map_err(unavailable)?;
        if actions.len() == 1 {
            fs::rename(&self.normal, &self.paused).map_err(unavailable)?;
        }
        batch.actions = actions;
        // Arm in memory before syncing so a sync failure leaves the
        // barrier active in this worker too. No tool may run on failure.
        batch.outstanding += 1;
        super::journal::sync_parent(&self.marker).map_err(unavailable)?;
        Ok(Some(self.lease.clone()))
    }

    pub(super) fn returned(&self) {
        if let Ok(mut batch) = self.batch.lock() {
            batch.outstanding -= 1;
        }
    }

    pub(super) fn can_checkpoint(&self) -> bool {
        self.batch.lock().is_ok_and(|b| b.outstanding == 0) && Arc::strong_count(&self.lease) == 1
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
        if let Ok(mut batch) = self.batch.lock()
            && !batch.actions.is_empty()
        {
            *batch = Batch::default();
            let _ = fs::remove_file(&self.paused);
            let _ = fs::remove_file(&self.marker);
        }
    }

    pub(super) fn warning(&self) -> Option<String> {
        let Ok(batch) = self.batch.lock() else {
            return Some(UNAVAILABLE.to_owned());
        };
        if batch.actions.is_empty() {
            return None;
        }
        let mut text = format!("{UNCERTAIN}\nThese approved actions may have run.");
        for action in &batch.actions {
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
        fs::rename(&self.paused, &self.normal).map_err(unavailable)?;
        super::journal::sync_parent(&self.normal).map_err(unavailable)?;
        self.checkpointed();
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use {super::*, serde_json::json};

    #[test]
    fn invalid_or_missing_marker_cannot_resume_the_paused_session() -> anyhow::Result<()> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("private/chat.json");
        let paused = path.with_extension("paused");
        let marker = path.with_extension("pending");
        private_file::prepare(&paused)?;
        let lock = Arc::new(tempfile::tempfile()?);
        let open = || Effects::open(&path, lock.clone(), true);
        assert!(open().is_err());
        private_file::prepare(&marker)?;
        let valid = r#"[{"tool":"edit_file","path":"file"}]"#;
        for invalid in ["[]", "invalid", r#"[{"tool":"edit_file","content":"x"}]"#] {
            fs::write(&marker, invalid)?;
            assert!(open().is_err());
        }
        fs::write(&marker, format!("{valid}{}", " ".repeat(LIMIT)))?;
        assert!(open().is_err());
        fs::write(&marker, valid)?;
        let effects = open().map_err(|_| anyhow::anyhow!("valid record rejected"))?;
        assert_eq!(effects.current_path(), paused);
        let detached = effects.lease.clone();
        assert!(!effects.can_checkpoint());
        drop(detached);
        effects
            .batch
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .outstanding = 1;
        assert!(!effects.can_checkpoint());
        effects.returned();
        assert!(effects.can_checkpoint());
        drop(effects);

        // Kill after a completed checkpoint has been renamed into place,
        // before either old sidecar has been removed.
        private_file::prepare(&path)?;
        let saved = open().map_err(|_| anyhow::anyhow!("checkpoint rejected"))?;
        assert!(saved.warning().is_none());
        saved.remove_stale();
        assert!(path.exists() && !paused.exists() && !marker.exists());
        Ok(())
    }

    #[test]
    fn marker_omits_external_arguments_and_excludes_read_only_tools() -> anyhow::Result<()> {
        let mut call = ToolCall {
            id: "private-id".into(),
            name: "mcp__fixture__operation".into(),
            arguments: json!({"path":"sensitive","body":"private"}),
            metadata: None,
            argument_diagnostic: None,
        };
        assert_eq!(
            serde_json::to_value(Action::from_call(&call))?,
            json!({"tool":"mcp__fixture__operation","path":null})
        );
        call.name = "read_file".into();
        assert!(Action::from_call(&call).is_none());
        Ok(())
    }
}
