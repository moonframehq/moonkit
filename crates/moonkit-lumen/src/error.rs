//! Failures of the worker transport. Provider failures travel over the control pipe.
pub type Result<T> = std::result::Result<T, Error>;

#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum Error {
    #[error("The ACP connection closed")]
    AgentEnded,
    #[error("The ACP writer stopped accepting messages")]
    AgentStalled,
    #[error("The application platform is already installed")]
    AlreadyInstalled,
    #[error("Could not encode the ACP message")]
    Encode(#[source] serde_json::Error),
    #[error("Could not open the ACP transport")]
    Io(#[from] std::io::Error),
}
