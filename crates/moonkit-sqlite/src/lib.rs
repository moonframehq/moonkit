//! SQLite write-ahead log (WAL) setup and checkpoints.
//!
//! The default build has no database dependency. Use [`Retry`] with elapsed
//! time from your own scheduler and [`CheckpointMode::sql`] with your driver.
//! The `connection` feature adds blocking operations on an app's rusqlite 0.41
//! connection. Leave it off in programs linking a different SQLite binding.
//!
//! The app sets the connection's busy timeout, durability, automatic checkpoint
//! threshold and schema. It decides when to run checkpoints and close readers.
//!
//! ## Startup policies
//!
//! These are independent SQLite busy and outer retry timeouts in the audited
//! stores. All retry BUSY and LOCKED. A probe skips the write if already in WAL.
//!
//! | Store | Busy | Retry | Delay | Request |
//! | --- | --- | --- | --- | --- |
//! | Moonframe Activity | 5 s | 10 s | 5 ms | Direct |
//! | Moonframe Store | 5 s | 10 s | 5 ms | Probe |
//! | Moonframe Notes, MoonMail Store | 10 s | 10 s | 10 ms | Probe |
//! | MoonMail Search | 5 s | 5 s | 10 ms | Probe |
//! | Sheprd Automate | 5 s | 10 s | 2, 4, 8, 16, then 20 ms | Probe |
//! | Sheprd Daemon, Push Relay, Traces | 10 s | 10 s | 10 ms | Probe |
//! | Sheprd Library | 5 s | 5 s | 10 ms | Direct |
//! | Sheprd Memory | 5 s | 5 s | 10 ms | Probe and retry other modes |
//! | Sheprd Orchestrator | 5 s | caller (5 s) | 10 ms | Probe |
//!
//! Push Relay uses FULL durability where several others choose NORMAL.
//! Activity falls back to PASSIVE only on a statement error. Keep that choice
//! local, as well as Traces' bounded RESTART and MoonMail's NOOP probes.
mod checkpoint;
#[cfg(feature = "connection")]
mod connection;
mod error;
mod retry;

#[cfg(feature = "connection")]
pub use crate::connection::{
    WalRequest, WalStatus, checkpoint, checkpoint_truncate_nowait, enable_wal, is_busy,
};
pub use crate::{
    checkpoint::{CheckpointMode, WalCheckpoint},
    error::{Error, Result},
    retry::Retry,
};
