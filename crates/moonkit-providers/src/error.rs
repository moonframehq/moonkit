/// Failure to configure an endpoint or fetch its catalog. Errors during
/// inference use the runner's shared classification directly.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum Error {
    #[error("expected HTTPS or loopback HTTP base URL without user info, query or fragment")]
    InvalidEndpoint,
    #[error("invalid provider credential")]
    InvalidCredential,
    #[error("provider returned no chat models")]
    NoModels,
    #[error(transparent)]
    Request(#[from] moonkit_llm::Error),
}

pub type Result<T, E = Error> = std::result::Result<T, E>;
