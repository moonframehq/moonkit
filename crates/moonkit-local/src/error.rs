use crate::Backend;

pub type Result<T, E = Error> = std::result::Result<T, E>;

/// Load and configuration errors. Inference uses the shared model errors.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum Error {
    #[error("{0:?} backend unavailable on this build or host")]
    BackendUnavailable(Backend),
    #[error("invalid local model path, identifier or generation parameters")]
    InvalidConfig,
    #[error("local inference does not support image input")]
    ImageUnsupported,
    #[error("GPU offload requested but unavailable")]
    GpuUnavailable,
    #[error("local model is busy")]
    Busy,
    #[error("could not start or communicate with local inference worker")]
    Worker(#[from] std::io::Error),
    #[error("local model worker stopped")]
    WorkerStopped,
    #[error("could not load the local model")]
    Load(#[source] Box<dyn std::error::Error + Send + Sync>),
}
