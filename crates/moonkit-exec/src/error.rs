/// A malformed request or a violation of the node's shared input rules.
/// The display text is the node's wire error. It can include untrusted input.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum Error {
    /// The payload could not be decoded as a v1 request.
    #[error("invalid system.exec.v1 request: {0}")]
    InvalidRequest(#[from] serde_json::Error),
    /// An argument cannot be passed as one process argument.
    #[error("process argument contains NUL: {0:?}")]
    ArgumentNul(String),
    /// The directory or an environment value contains a NUL.
    #[error("working directory and environment values must not contain NUL")]
    DirectoryOrValueNul,
    /// The executable name is empty or contains a NUL.
    #[error("program must not be empty or contain NUL")]
    InvalidProgram,
    /// An incoming environment key is malformed or outside the allowlist.
    #[error("environment variable '{0}' is not allowed for node execution")]
    ForbiddenKey(String),
}

/// Result of checking a request.
pub type Result<T, E = Error> = std::result::Result<T, E>;
