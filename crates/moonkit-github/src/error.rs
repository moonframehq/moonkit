pub type Result<T, E = Error> = std::result::Result<T, E>;

/// Errors in the cache or its built-in stores. Apps can wrap these in their
/// own persistence error.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum Error {
    #[error("invalid GitHub {0}")]
    Invalid(&'static str),
    #[error("GitHub cache capacity exceeded")]
    Capacity,
    #[error("unsupported GitHub cache version {0}")]
    Version(u32),
    #[error("invalid GitHub cache data")]
    Encoding(#[from] serde_json::Error),
    #[cfg(any(feature = "json", feature = "sqlite"))]
    #[error("GitHub cache file operation failed")]
    Io(#[from] std::io::Error),
    #[cfg(feature = "sqlite")]
    #[error("GitHub cache database operation failed")]
    Sqlite(#[from] rusqlite::Error),
}
