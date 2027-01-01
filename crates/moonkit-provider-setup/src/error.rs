pub type Result<T, E = Error> = std::result::Result<T, E>;

#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum Error {
    #[error(
        "Use an HTTPS base URL or an HTTP loopback address without credentials, query or fragment"
    )]
    InvalidBaseUrl,
    #[error("Invalid local model source or repository path")]
    InvalidLocalModel,
    #[error("Unknown local model")]
    UnknownLocalModel,
    #[error("The requested model backend is unavailable")]
    BackendUnavailable,
    #[error("The model requires {required_gb} GB of RAM, but only {total_gb} GB are installed")]
    InsufficientMemory { required_gb: u32, total_gb: u32 },
    #[error("Local model service failed")]
    LocalHost(#[source] Box<dyn std::error::Error + Send + Sync>),
    #[error("Local model cache operation failed")]
    Cache(#[source] std::io::Error),
    #[error("Incomplete or invalid local model weights")]
    InvalidWeights,
    #[error("Hugging Face request failed")]
    Hub(#[source] Box<dyn std::error::Error + Send + Sync>),
    #[error("Hugging Face returned HTTP {0}")]
    HubStatus(u16),
    #[error("Invalid model catalog or repository metadata")]
    InvalidCatalog,
    #[error("Enter the API base URL without the completion path")]
    CompletionEndpoint,
    #[error("Operation cancelled")]
    Cancelled,
    #[error("Sign-in expired. Start again")]
    Expired,
    #[error("Authorization was denied")]
    AccessDenied,
    #[error("The authorization is no longer valid. Sign in again")]
    LoginRequired,
    #[error("Invalid OAuth configuration or unsupported provider")]
    OAuthConfig,
    #[error("Invalid authorization code or state")]
    InvalidCallback,
    #[error("Invalid response from the authorization service")]
    InvalidResponse,
    #[error("Authorization service returned HTTP {0}")]
    HttpStatus(u16),
    #[error("The credential does not belong to this provider or destination")]
    WrongDestination,
    #[error("Could not access host credential storage")]
    Store(#[source] Box<dyn std::error::Error + Send + Sync>),
    #[error("Model discovery failed")]
    Discovery(#[from] moonkit_providers::Error),
    #[error("Could not open the local sign-in callback")]
    Callback(#[from] std::io::Error),
    #[cfg(feature = "network")]
    #[error("Could not reach the authorization service")]
    Network(#[source] reqwest::Error),
}
