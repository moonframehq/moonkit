//! A profile owns one local inference process. Workers send one bounded
//! request per private connection. Dropping the connection cancels the turn.

// keep-sorted start
mod client;
mod host;
mod socket;
mod wire;
// keep-sorted end
#[cfg(test)]
mod tests;

use std::io;

use {
    moonkit_provider_setup::local::{Hardware, LocalModelEntry, ModelState},
    serde::{Deserialize, Serialize},
};

#[cfg(test)]
pub(crate) use client::resolve;
pub(crate) use client::{manage, prepare};
pub use socket::run;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize)]
enum Profile {
    Sheprd,
    Simple,
}

impl Profile {
    fn parse(value: &str) -> Result<Self> {
        match value {
            "sheprd" => Ok(Self::Sheprd),
            "simple" => Ok(Self::Simple),
            _ => Err(Error::Rejected(Failure::Invalid)),
        }
    }

    fn name(self) -> &'static str {
        match self {
            Self::Sheprd => "sheprd",
            Self::Simple => "simple",
        }
    }
}

/// A download requires explicit confirmation of this exact model. The
/// other operations have no network capability, even on a cache miss.
#[derive(Serialize, Deserialize)]
pub(crate) enum Operation {
    Hardware,
    Inspect(LocalModelEntry),
    Download(LocalModelEntry),
    Load(LocalModelEntry),
    Unload(LocalModelEntry),
    Remove(LocalModelEntry),
}

#[derive(Debug, Serialize, Deserialize)]
pub(crate) struct Status {
    pub hardware: Hardware,
    pub cached: bool,
    pub state: ModelState,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, thiserror::Error)]
pub(crate) enum Failure {
    #[error("This local model request is invalid")]
    Invalid,
    #[error("The local model service is busy")]
    Busy,
    #[error("Download the local model in provider settings first")]
    Missing,
    #[error("The local model cache is incomplete or inaccessible")]
    Cache,
    #[error("A download may use up to 64 GiB and must leave at least 2 GiB free")]
    Capacity,
    #[error("Local model download failed")]
    Download,
    #[error("The requested local backend is unavailable")]
    Backend,
    #[error("Insufficient memory for this model")]
    Memory,
    #[error("Local model operation cancelled")]
    Cancelled,
    #[error("Local model context length exceeded")]
    Context,
    #[error("Local model context filled during generation")]
    ContextInterrupted,
    #[error("Local model inference failed")]
    Inference,
    #[error("Local model request timed out")]
    Timeout,
    #[error("Local model stream interrupted")]
    Interrupted,
}

#[derive(Debug, thiserror::Error)]
pub(crate) enum Error {
    #[error(transparent)]
    Rejected(#[from] Failure),
    #[error("Local model service I/O failed")]
    Io(#[from] io::Error),
    #[error("Invalid local model message")]
    Codec(#[from] serde_json::Error),
    #[error("Local model service directory unavailable")]
    Path(#[from] crate::platform::PathError),
    #[error("Local model service directory is not private")]
    Privacy(#[from] crate::private_file::Error),
    #[error("Local model service startup failed")]
    Startup(#[from] tokio::task::JoinError),
    #[error("Local model operation failed")]
    Setup(#[from] moonkit_provider_setup::Error),
    #[error("Local model service protocol error")]
    Protocol,
}

type Result<T> = std::result::Result<T, Error>;

fn validate(entry: &LocalModelEntry) -> Result<()> {
    entry.validate_download_source()?;
    if entry.gpu_layers > 1024 || entry.id().len() > 8192 {
        return Err(Failure::Invalid.into());
    }
    Ok(())
}
