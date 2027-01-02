//! A v1 snapshot followed by bounded JSON text sequences (RS, record, LF).
//! Neither delimiter can occur unescaped in a compact JSON record. Keep the
//! log in the same inode so the tool approval barrier moves it with the base.
//! Older workers reject trailing data instead of resuming a stale snapshot.

use std::{
    fs::File,
    io::{self, Write},
    path::Path,
    sync::{Arc, OnceLock},
};

use {
    serde::{Deserialize, Serialize},
    uuid::Uuid,
};

use super::{ChatMessage, MAX_HISTORY, Session, State, private_file};

const RS: u8 = 0x1e;
const MAX_RECORD: usize = 256 * 1024;
const MAX_RECORDS: usize = 128;

#[derive(Clone, Copy, Default)]
pub(super) struct Cursor {
    size: u64,
    records: usize,
}

impl Cursor {
    pub(super) fn snapshot(size: u64) -> Self {
        Self { size, records: 0 }
    }
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Record<T> {
    base: Uuid,
    checkpoint: Uuid,
    messages: T,
}

pub(in crate::worker) struct Plan {
    cursor: Cursor,
    base: Uuid,
    previous: Arc<Vec<ChatMessage>>,
}

pub(in crate::worker) enum Append {
    Saved,
    Snapshot(Vec<ChatMessage>),
}

impl State {
    pub(in crate::worker) fn append_plan(&self, pending: &Self) -> Option<Plan> {
        // Pending starts as our header. A tool checkpoint replaces it with a
        // complete history. A route change can invalidate private metadata.
        if self.cursor.size == 0
            || self.cursor.records >= MAX_RECORDS
            || !self.has_history()
            || self.interrupted
            || !pending.history.is_empty()
            || self.history_choice != pending.history_choice
            || self.history_origin != pending.history_origin
            || self.history_scope != pending.history_scope
        {
            return None;
        }
        Some(Plan {
            cursor: self.cursor,
            base: self.checkpoint.as_deref()?.parse().ok()?,
            previous: self.history.clone(),
        })
    }

    pub(super) fn read_log(path: &Path, bytes: &[u8], cwd: &Path) -> io::Result<Self> {
        let invalid = io::ErrorKind::InvalidData;
        let mut parts = bytes.split(|b| *b == RS).peekable();
        let snapshot = parts.next().ok_or(invalid)?;
        let mut state: Self = serde_json::from_slice(snapshot)?;
        if state.version != 1 || state.cwd != cwd {
            return Err(invalid.into());
        }
        state.cursor = Cursor::snapshot(snapshot.len() as u64);
        while let Some(part) = parts.next() {
            if part.len() > MAX_RECORD || state.cursor.records >= MAX_RECORDS || state.interrupted {
                return Err(invalid.into());
            }
            let Some(json) = part.strip_suffix(b"\n") else {
                // Only a torn final append can be discarded. The caller holds
                // the session lock and has checked the private file and cwd.
                if parts.peek().is_some() || part.contains(&b'\n') {
                    return Err(invalid.into());
                }
                let file = File::options().write(true).open(path)?;
                file.set_len(state.cursor.size)?;
                file.sync_data()?;
                break;
            };
            let row: Record<Vec<ChatMessage>> = serde_json::from_slice(json)?;
            if state
                .checkpoint
                .as_deref()
                .and_then(|id| Uuid::parse_str(id).ok())
                != Some(row.base)
                || row.base == row.checkpoint
                || row.messages.is_empty()
            {
                return Err(invalid.into());
            }
            Arc::make_mut(&mut state.history).extend(row.messages);
            state.checkpoint = Some(row.checkpoint.to_string());
            state.cursor.size += 1 + part.len() as u64;
            state.cursor.records += 1;
        }
        Ok(state)
    }
}

// A large attachment goes through the streaming snapshot writer. Do not
// allocate another copy of it just to decide that it cannot be appended.
struct Buffer(Vec<u8>);

impl Write for Buffer {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        if bytes.len() > MAX_RECORD - self.0.len() {
            return Err(io::ErrorKind::FileTooLarge.into());
        }
        self.0.extend_from_slice(bytes);
        Ok(bytes.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

impl Plan {
    fn encode(&self, history: &[ChatMessage], checkpoint: Uuid) -> Option<Vec<u8>> {
        let messages = history.strip_prefix(self.previous.as_slice())?;
        if messages.is_empty() {
            return None;
        }
        let mut buffer = Buffer(vec![RS]);
        serde_json::to_writer(&mut buffer, &Record {
            base: self.base,
            checkpoint,
            messages,
        })
        .ok()?;
        buffer.0.push(b'\n');
        (self.cursor.size + buffer.0.len() as u64 <= MAX_HISTORY).then_some(buffer.0)
    }

    fn write(&self, path: &Path, bytes: &[u8]) -> io::Result<Cursor> {
        if !private_file::check_existing(path).map_err(io::Error::other)? {
            return Err(io::ErrorKind::NotFound.into());
        }
        let mut file = File::options().append(true).open(path)?;
        if file.metadata()?.len() != self.cursor.size {
            return Err(io::ErrorKind::InvalidData.into());
        }
        file.write_all(bytes)?;
        file.sync_data()?;
        Ok(Cursor {
            size: self.cursor.size + bytes.len() as u64,
            records: self.cursor.records + 1,
        })
    }

    pub(in crate::worker) async fn apply(
        self,
        session: &mut Session,
        history: Vec<ChatMessage>,
        appending: &OnceLock<()>,
    ) -> io::Result<Append> {
        let checkpoint = Uuid::new_v4();
        let (plan, history, bytes) = tokio::task::spawn_blocking(move || {
            let bytes = self.encode(&history, checkpoint);
            (self, history, bytes)
        })
        .await?;
        let Some(bytes) = bytes else {
            return Ok(Append::Snapshot(history));
        };
        // From this point drive() waits out cancellation. Even a broken pipe
        // cannot release the session lock while this task can still write.
        let effects = session.effects.clone();
        let path = session.path.clone();
        let _ = appending.set(());
        let cursor = tokio::task::spawn_blocking(move || {
            let result = plan.write(&path, &bytes);
            drop(effects);
            result
        })
        .await
        .map_err(io::Error::other)
        .and_then(std::convert::identity)
        .inspect_err(|_| session.effects.durability.fail())?;
        let state = &mut session.state;
        state.history = history.into();
        state.cursor = cursor;
        state.encoded = Default::default();
        state.checkpoint = Some(checkpoint.to_string());
        Ok(Append::Saved)
    }
}

#[cfg(test)]
mod tests;
