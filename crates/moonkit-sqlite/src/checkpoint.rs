/// The two checkpoint operations shared by the stores.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum CheckpointMode {
    /// Copy what readers allow without waiting for them.
    Passive,
    /// Wait according to the connection's busy handler and shrink the WAL on success.
    Truncate,
}

impl CheckpointMode {
    /// Run as a query to retain SQLite's three result columns. Like the stores,
    /// this targets all attached databases. Use a single database for frame counts.
    #[must_use]
    pub const fn sql(self) -> &'static str {
        match self {
            Self::Passive => "PRAGMA wal_checkpoint(PASSIVE)",
            Self::Truncate => "PRAGMA wal_checkpoint(TRUNCATE)",
        }
    }
}

/// SQLite's checkpoint row, in column order. A passive checkpoint can leave
/// frames behind even with a zero busy flag.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct WalCheckpoint {
    /// SQLite returned SQLITE_BUSY if this is nonzero.
    pub busy: i64,
    /// Frames in the log, or -1 if unavailable.
    pub log_frames: i64,
    /// Frames copied back at the end of the operation, or -1 if unavailable.
    pub checkpointed_frames: i64,
}

impl WalCheckpoint {
    /// Frames still outstanding, if SQLite reported both counts.
    #[must_use]
    pub fn remaining(self) -> Option<u64> {
        let total = u64::try_from(self.log_frames).ok()?;
        total.checked_sub(u64::try_from(self.checkpointed_frames).ok()?)
    }
}
