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

use super::{Status, run::Outcome};

const RETENTION: u64 = 24 * 60 * 60;
const MAX_ENTRIES: usize = 32;
const MAX_BYTES: u64 = 4 * 1024 * 1024;

fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}

// Preserve the original flat JSON representation. Only this boundary can
// express a running task with a result or a finished task without an end.
#[derive(Serialize, Deserialize)]
struct Record<S> {
    id: S,
    choice: S,
    status: Status,
    started: u64,
    finished: Option<u64>,
    result: Option<S>,
    tokens: Option<u64>,
}

enum State {
    Running(CancellationToken),
    Finished { at: u64, outcome: Outcome },
}

pub(super) struct Entry {
    pub id: String,
    pub choice: String,
    started: u64,
    state: State,
}

impl Entry {
    pub fn new(id: String, choice: String, stop: CancellationToken) -> Self {
        Self {
            id,
            choice,
            started: now(),
            state: State::Running(stop),
        }
    }

    fn restore(record: Record<String>, interrupted_at: u64) -> io::Result<Self> {
        let Record {
            id,
            choice,
            status,
            started,
            finished,
            result,
            tokens,
        } = record;
        let invalid = || io::Error::from(io::ErrorKind::InvalidData);
        let outcome = match status {
            Status::Completed => Outcome::Completed {
                text: result.ok_or_else(invalid)?,
                tokens,
            },
            // Older workers cleared the text but kept the token count
            // when saving a completed job failed. Discard that stale count.
            Status::Failed if result.is_none() => Outcome::Failed,
            Status::Running
            | Status::Cancelled
            | Status::Failed
            | Status::Interrupted
            | Status::TimedOut
            | Status::TooLarge
                if result.is_some() || tokens.is_some() =>
            {
                return Err(invalid());
            },
            Status::Running | Status::Interrupted => Outcome::Interrupted,
            Status::Cancelled => Outcome::Cancelled,
            Status::Failed => Outcome::Failed,
            Status::TimedOut => Outcome::TimedOut,
            Status::TooLarge => Outcome::TooLarge,
        };
        let at = match (status == Status::Running, finished) {
            (true, None) => interrupted_at,
            (false, Some(at)) => at,
            (true, Some(_)) | (false, None) => return Err(invalid()),
        };
        Ok(Self {
            id,
            choice,
            started,
            state: State::Finished { at, outcome },
        })
    }

    pub fn stop(&self) -> Option<&CancellationToken> {
        match &self.state {
            State::Running(token) => Some(token),
            State::Finished { .. } => None,
        }
    }

    pub fn close(&mut self, outcome: Outcome) {
        self.state = State::Finished { at: now(), outcome };
    }

    fn record(&self) -> Record<&str> {
        let (status, finished) = match &self.state {
            State::Running(_) => (Status::Running, None),
            State::Finished { at, outcome } => (outcome.status(), Some(*at)),
        };
        let (result, tokens) = self.completed().unzip();
        Record {
            id: &self.id,
            choice: &self.choice,
            started: self.started,
            status,
            finished,
            result,
            tokens: tokens.flatten(),
        }
    }

    pub fn completed(&self) -> Option<(&str, Option<u64>)> {
        if let State::Finished {
            outcome: Outcome::Completed { text, tokens },
            ..
        } = &self.state
        {
            return Some((text, *tokens));
        }
        None
    }

    pub fn metadata(&self) -> Value {
        let record = self.record();
        json!({"task_id":self.id, "status":record.status, "started_at":self.started,
               "finished_at":record.finished, "tokens":record.tokens})
    }
}

impl Serialize for Entry {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        self.record().serialize(serializer)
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

#[derive(Debug, thiserror::Error)]
pub(super) enum StartError {
    #[error(transparent)]
    Limit(#[from] Limit),
    #[error("{}", super::STORAGE)]
    Storage(#[from] io::Error),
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
        let saved: Saved<Vec<Record<String>>> = serde_json::from_slice(&bytes)?;
        if saved.session != session || saved.entries.len() > MAX_ENTRIES {
            return Err(io::ErrorKind::InvalidData.into());
        }
        let mut interrupted = 0;
        let interrupted_at = now();
        for record in saved.entries {
            interrupted += usize::from(record.status == Status::Running);
            store.entries.push(Entry::restore(record, interrupted_at)?);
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
            .retain(|entry| entry.record().finished.is_none_or(|when| when >= cutoff));
    }

    pub async fn start(&mut self, entry: Entry) -> Result<(), StartError> {
        let displaced = self.insert(entry)?;
        if let Err(error) = self.save().await {
            self.entries.pop();
            if let Some((index, old)) = displaced {
                self.entries.insert(index, old);
            }
            return Err(error.into());
        }
        Ok(())
    }

    fn insert(&mut self, entry: Entry) -> Result<Option<(usize, Entry)>, Limit> {
        self.prune();
        if self.entries.iter().filter(|e| e.stop().is_some()).count() >= 2 {
            return Err(Limit::Running);
        }
        let displaced = if self.entries.len() >= MAX_ENTRIES {
            let index = self
                .entries
                .iter()
                .position(|e| e.stop().is_none())
                .ok_or(Limit::Capacity)?;
            Some((index, self.entries.remove(index)))
        } else {
            None
        };
        self.entries.push(entry);
        Ok(displaced)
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
