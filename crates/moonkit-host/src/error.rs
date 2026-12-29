/// Failure to represent a search path in the host environment.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum Error {
    /// Encoding zero directories as an empty PATH would add a working-directory entry.
    #[error("cannot construct PATH without any search directories")]
    EmptySearchPath,
    /// A directory contains a reserved character for this platform.
    #[error("cannot construct PATH: {0}")]
    Join(#[from] std::env::JoinPathsError),
}

/// Result of building a child environment value.
pub type Result<T, E = Error> = std::result::Result<T, E>;
