//! Provider setup adapted from Moltis (see LICENSE.md). Host applications own
//! secrets and persistence. The default build exposes the catalog and settings.
//! Enable `network` for OAuth, discovery and cancellable model checks on Tokio.
//! Enable `local-models` for Hugging Face search, a disk cache and host-backed
//! model lifecycle operations. Neither feature starts a runtime.

// keep-sorted start
mod catalog;
mod config;
mod error;
pub mod local;
mod models;
#[cfg(feature = "network")]
mod oauth;
#[cfg(feature = "network")]
mod probe;
mod url_policy;
// keep-sorted end

pub use {
    catalog::{AuthType, KnownProvider, known_provider, known_providers, normalize_provider_name},
    config::{
        AutoDetectedProviderSource, CredentialHost, CredentialSource, KeySource, ProviderConfig,
        config_with_saved_keys, custom_provider_name, detect_provider_sources,
        normalize_model_list, offered_providers, resolve_api_key,
    },
    error::{Error, Result},
    models::{
        DisabledModelsStore, UnsupportedModelInfo, model_candidates, prioritize_models,
        with_reasoning_variants,
    },
    url_policy::normalize_base_url,
};

#[cfg(any(feature = "network", feature = "local-models"))]
pub use tokio_util::sync::CancellationToken;
#[cfg(feature = "network")]
pub use {
    models::discover_models,
    oauth::{BrowserLogin, LoginPrompt, OAuthClient, OAuthTokens},
    probe::{
        ProbeFailure, ProbeOutcome, ProbeProgress, ProbeRunner, ProbeStatus, ProbeTarget,
        probe_model,
    },
};
