//! Durable Lumen sessions in private SQLite databases.
//!
//! [`SqliteStore`] implements the [`Store`] of `moonkit-lumen`. This crate
//! links SQLite and is separate so that `moonkit-lumen` never does. It keeps
//! records and makes no provider, tool or recovery decision.
//!
//! **Everything here blocks** on files, locks and disk syncs. It starts no
//! thread and no runtime. Async code goes through [`Sessions`], which calls it
//! on threads that may wait.
//!
//! ```no_run
//! use moonkit_lumen::durable::{SessionId, SessionScope, Sessions, UnixMillis};
//! use moonkit_lumen_durable::{BootId, SqliteStore};
//! # async fn run(now: UnixMillis) -> Result<(), Box<dyn std::error::Error>> {
//! let store = SqliteStore::new("/home/me/.local/state/lumen", BootId::current().ok());
//! let sessions = Sessions::new(store);
//! let scope = SessionScope::new("default", "/home/me/project", SessionId::random())?;
//! let writer = sessions.create(scope.clone()).await?;
//! writer.close().await?;
//! let writer = sessions.open(scope, now).await?;
//! # Ok(())
//! # }
//! ```
//!
//! # Files
//!
//! A session has a directory of its own, named by a digest of its scope. In it
//! lie `session.db` and SQLite's `-wal` and `-shm`, a `.lock` that the one
//! writer holds, a `.marker`, and `.content` with attachments named by their
//! SHA-256. They stay when the session closes, since a viewer creates none of
//! them. Use a local file system, since SQLite's log needs shared memory and
//! working locks.
//!
//! On Unix all are private: symlinks, hard links, other users' files and files
//! others can read are refused. **On Windows neither owners, permissions nor
//! hard links are checked.** New files inherit the permissions of their
//! directory, so keep the root inside the user's profile, never in a directory
//! that other users can write to or read.
//!
//! Never open the database file by other means in a program that has a handle
//! to it. On Unix, closing any descriptor to a file drops the process's locks
//! on it, SQLite's included.
//!
//! # What a hard reset may lose
//!
//! Commits use `synchronous=NORMAL`: a killed process loses none, but a power
//! cut can lose the latest. A marker detects that case. It is `open`, with the
//! machine's [`BootId`], from before the first commit until an orderly close.
//! Finding it open from another boot, missing, unreadable or at odds with the
//! records holds the session for review. Where the boot ID cannot be read, any
//! exit without a close does.
//!
//! Only a commit that records an action in the journal syncs, once, before it
//! returns. Attachments are synced when the session closes, and verified each
//! time they are read. The directories of a new session are synced before
//! its first record.
//!
//! Opening a session removes attachments that no submission names, unless the
//! session is held: the records that name them may be what is missing.
//!
//! Tests kill real processes and inject failures at every sync and rename.
//! They do not cut power, which needs a virtual machine.
//!
//! [`Sessions`]: moonkit_lumen::durable::Sessions
//! [`Store`]: moonkit_lumen::durable::Store

mod boot;
mod content;
mod database;
mod disk;
mod error;
mod files;
mod marker;
mod reader;
mod records;
mod reset;
mod store;
#[cfg(test)]
mod tests;
mod writer;

pub use crate::{
    boot::BootId,
    content::StagedContent,
    error::{Error, Result},
    reader::SqliteReader,
    store::SqliteStore,
    writer::SqliteWriter,
};
