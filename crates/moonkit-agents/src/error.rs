/// Failure to decode a canonical agent identity.
#[derive(Debug, PartialEq, Eq, thiserror::Error)]
#[non_exhaustive]
pub enum Error {
    /// The value was not a canonical, case-sensitive wire name.
    #[error("unknown agent {0:?}")]
    UnknownAgent(String),
}

/// A result of decoding agent metadata.
pub type Result<T, E = Error> = std::result::Result<T, E>;
