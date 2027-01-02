use crate::protocol::Event;

pub(super) type Result<T> = std::result::Result<T, Error>;

#[derive(Debug, thiserror::Error)]
pub(crate) enum Error {
    // keep-sorted start
    #[error("Confirm an available model and its destination for this task.")]
    Auxiliary,
    #[error("Model checks are already running. Try again when they finish.")]
    Busy,
    #[error("Provider operation cancelled")]
    Cancelled,
    #[error("Settings changed, but the previous credential could not be removed from storage")]
    Cleanup(#[source] crate::providers::credentials::Error),
    #[error("Unlock your system credential store and try again")]
    Credential(#[from] crate::providers::credentials::Error),
    #[error("Cannot reach the provider's model list. Check its address and API key.")]
    Discovery(#[from] moonkit_providers::Error),
    #[error("Cannot import this credential. Check the selected source, permissions and provider.")]
    Import,
    #[error("Invalid provider settings. Check the alias, endpoint, API key and model IDs.")]
    Invalid,
    #[error("Cannot access provider settings")]
    Io(#[from] std::io::Error),
    #[error("Cannot read provider settings")]
    Json(#[from] serde_json::Error),
    #[error("Provider rate limit reached. Try again in {0} seconds.")]
    Limited(u64),
    #[cfg(all(unix, feature = "local"))]
    #[error("{0}")]
    Local(#[from] crate::local_models::Error),
    #[cfg(all(unix, feature = "local"))]
    #[error("Confirm this local model action before continuing.")]
    LocalConsent,
    #[error("This model is unavailable. Choose an enabled model in Settings.")]
    Missing,
    #[error("Confirm that model checks may incur charges")]
    NeedsConsent,
    #[error("Enter a new key for this destination or sign in again")]
    NeedsKey,
    #[error("Cannot find your settings folder")]
    Path(#[from] crate::platform::PathError),
    #[error("Cannot replace provider settings")]
    Persist(#[from] tempfile::PersistError),
    #[error("Provider settings require a private directory")]
    Private(#[from] crate::private_file::Error),
    #[error("Invalid provider request or incompatible helper version")]
    Protocol,
    #[error(
        "Choose up to eight distinct, available fallback models in this profile. Exclude the primary model."
    )]
    Route,
    #[error("{0}")]
    Setup(#[from] moonkit_provider_setup::Error),
    #[error("Provider settings changed. Reload them and try again.")]
    Stale,
    #[error("Provider settings changed but could not be synced. Reload settings before retrying.")]
    Sync(#[source] std::io::Error),
    #[error("Provider operation timed out")]
    Timeout,
    #[error("Provider settings exceed the size limit")]
    TooLarge,
    #[error("This provider is unavailable in this build")]
    Unavailable,
    #[error("Provider task interrupted")]
    Worker(#[from] tokio::task::JoinError),
    // keep-sorted end
}

impl Error {
    pub(super) fn event(&self) -> Event {
        let code = match self {
            Self::Busy => "busy",
            Self::Limited(_) => "limited",
            Self::Cancelled | Self::Setup(moonkit_provider_setup::Error::Cancelled) => "cancelled",
            Self::Cleanup(_) => "cleanup",
            Self::Setup(moonkit_provider_setup::Error::Expired) => "expired",
            Self::Credential(_) | Self::NeedsKey => "credential",
            Self::Discovery(_) => "discovery",
            Self::Import => "import",
            Self::Auxiliary | Self::Invalid | Self::NeedsConsent | Self::Route => "invalid",
            #[cfg(all(unix, feature = "local"))]
            Self::Local(crate::local_models::Error::Rejected(
                crate::local_models::Failure::Cancelled,
            )) => "cancelled",
            #[cfg(all(unix, feature = "local"))]
            Self::Local(_) => "local",
            #[cfg(all(unix, feature = "local"))]
            Self::LocalConsent => "consent",
            Self::Missing => "missing",
            Self::Protocol => "protocol",
            Self::Setup(_) => "setup",
            Self::Stale => "stale",
            Self::Timeout => "timeout",
            Self::TooLarge => "limit",
            Self::Unavailable => "unavailable",
            _ => "storage",
        };
        Event::Error {
            code: code.into(),
            message: self.to_string(),
        }
    }
}
