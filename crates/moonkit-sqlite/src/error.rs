use std::time::Duration;

/// A policy validation or database error.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum Error {
    /// A zero delay would spin while SQLite is locked.
    #[error("the first retry delay must be positive")]
    ZeroDelay,
    /// The first delay already exceeds the cap.
    #[error("initial retry delay {initial:?} exceeds maximum {maximum:?}")]
    InvalidCap {
        initial: Duration,
        maximum: Duration,
    },
    /// SQLite failed, including contention left after the last attempt.
    #[cfg(feature = "connection")]
    #[error(transparent)]
    Sqlite(#[from] rusqlite::Error),
}

/// Result of configuring retries or using the connection adapter.
pub type Result<T, E = Error> = std::result::Result<T, E>;
