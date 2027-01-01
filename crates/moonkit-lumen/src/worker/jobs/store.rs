//! One bounded private ledger under the session's exclusive file lock.
//! No executable payload, provider credentials or parent history is stored.
use std::{
    fs::File,
    io::{self, Read, Write},
    path::{Path, PathBuf},
    sync::Arc,
    time::{SystemTime, UNIX_EPOCH},
};

use {
    crate::private_file,
    moonkit_provider_setup::CancellationToken,
    serde::{Deserialize, Serialize},
    serde_json::{Value, json},
};

use super::Status;

const RETENTION: u64 = 24 * 60 * 60;
const MAX_ENTRIES: usize = 32;
const MAX_BYTES: u64 = 4 * 1024 * 1024;

fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}

#[derive(Serialize, Deserialize)]
pub(super) struct Entry {
    pub id: String,
    pub choice: String,
    pub status: Status,
    started: u64,
    finished: Option<u64>,
    pub result: Option<String>,
    pub tokens: Option<u64>,
    #[serde(skip)]
    pub stop: Option<CancellationToken>,
}

impl Entry {
    pub fn new(id: String, choice: String, stop: CancellationToken) -> Self {
        Self {
            id,
            choice,
            started: now(),
            status: Status::Running,
            finished: None,
            result: None,
            tokens: None,
            stop: Some(stop),
        }
    }

    pub fn close(&mut self, status: Status) {
        self.stop = None;
        self.status = status;
        self.finished = Some(now());
    }

    pub fn metadata(&self) -> Value {
        json!({"task_id":self.id, "status":self.status, "started_at":self.started,
               "finished_at":self.finished, "tokens":self.tokens})
    }
}

pub(super) struct Store {
    path: PathBuf,
    lock: Arc<File>,
    session: String,
    pub entries: Vec<Entry>,
}

#[derive(Serialize, Deserialize)]
struct Saved<T> {
    session: String,
    entries: T,
}

#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub(super) enum Limit {
    #[error("Two background tasks are already running")]
    Running,
    #[error("Background task limit reached")]
    Capacity,
}

impl Store {
    pub fn open(path: PathBuf, session: &str, lock: Arc<File>) -> io::Result<(Self, usize)> {
        let mut store = Self {
            path,
            lock,
            session: session.to_owned(),
            entries: vec![],
        };
        if !private_file::check_existing(&store.path).map_err(io::Error::other)? {
            return Ok((store, 0));
        }
        let mut bytes = Vec::new();
        File::open(&store.path)?
            .take(MAX_BYTES + 1)
            .read_to_end(&mut bytes)?;
        if bytes.len() as u64 > MAX_BYTES {
            return Err(io::ErrorKind::InvalidData.into());
        }
        let saved: Saved<Vec<Entry>> = serde_json::from_slice(&bytes)?;
        if saved.session != session || saved.entries.len() > MAX_ENTRIES {
            return Err(io::ErrorKind::InvalidData.into());
        }
        store.entries = saved.entries;
        let mut interrupted = 0;
        for job in &mut store.entries {
            if job.status == Status::Running {
                job.close(Status::Interrupted);
                interrupted += 1;
            }
        }
        let count = store.entries.len();
        store.prune();
        if interrupted > 0 || count != store.entries.len() {
            write(&store.path, &store.encode()?)?;
        }
        Ok((store, interrupted))
    }

    pub fn prune(&mut self) {
        let cutoff = now().saturating_sub(RETENTION);
        self.entries
            .retain(|entry| entry.finished.is_none_or(|when| when >= cutoff));
    }

    pub fn insert(&mut self, entry: Entry) -> Result<(), Limit> {
        self.prune();
        if self
            .entries
            .iter()
            .filter(|e| e.status == Status::Running)
            .count()
            >= 2
        {
            return Err(Limit::Running);
        }
        if self.entries.len() >= MAX_ENTRIES {
            let index = self
                .entries
                .iter()
                .position(|e| e.status != Status::Running)
                .ok_or(Limit::Capacity)?;
            self.entries.remove(index);
        }
        self.entries.push(entry);
        Ok(())
    }

    fn encode(&self) -> io::Result<Vec<u8>> {
        let bytes = serde_json::to_vec(&Saved {
            session: self.session.clone(),
            entries: &self.entries,
        })?;
        if bytes.len() as u64 > MAX_BYTES {
            return Err(io::ErrorKind::InvalidData.into());
        }
        Ok(bytes)
    }

    pub async fn save(&self) -> io::Result<()> {
        let path = self.path.clone();
        let bytes = self.encode()?;
        // A blocking write may outlive shutdown of the async worker. Keep
        // the session locked until the rename so a resumed worker cannot
        // race a pending write from the previous instance.
        let lock = self.lock.clone();
        tokio::task::spawn_blocking(move || {
            let _guard = lock;
            write(&path, &bytes)
        })
        .await?
    }
}

fn write(path: &Path, bytes: &[u8]) -> io::Result<()> {
    private_file::check_existing(path).map_err(io::Error::other)?;
    let dir = path.parent().ok_or(io::ErrorKind::InvalidInput)?;
    let mut file = tempfile::NamedTempFile::new_in(dir)?;
    file.write_all(bytes)?;
    file.as_file().sync_all()?;
    file.persist(path).map_err(|e| e.error)?;
    super::super::journal::sync_parent(path)
}

#[cfg(test)]
mod tests;
