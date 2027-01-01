//! Offline model inference adapted from Moltis (81e2eba2, see LICENSE-MOLTIS.md).
//!
//! By default, resolve model settings and prepare prompts without a runtime.
//! Enable `gguf` for llama.cpp, `mlx` for an Apple Silicon MLX-LM worker,
//! and `lifecycle` to share loaded providers via the setup crate's lifecycle
//! manager. Native providers run under the caller's Tokio runtime.
//! No feature fetches weights. Supply approved paths from a private cache.

// keep-sorted start
mod config;
#[cfg(feature = "gguf")]
mod devices;
mod error;
#[cfg(feature = "gguf")]
mod gguf;
#[cfg(feature = "lifecycle")]
mod host;
#[cfg(any(feature = "gguf", feature = "mlx"))]
mod lazy;
#[cfg(feature = "mlx")]
mod mlx;
#[cfg(any(feature = "gguf", feature = "mlx"))]
mod provider;
#[cfg(feature = "gguf")]
mod tools;
// keep-sorted end

#[cfg(feature = "gguf")]
pub use devices::{GgufRuntimeDevice, GgufRuntimeSupport, detect_runtime_support};
#[cfg(feature = "gguf")]
pub use gguf::loaded_llama_model_bytes;
#[cfg(all(feature = "lifecycle", any(feature = "gguf", feature = "mlx")))]
pub use host::registry::LocalHost;
#[cfg(feature = "lifecycle")]
pub use host::{SystemInfo, detect_hardware};
#[cfg(any(feature = "gguf", feature = "mlx"))]
pub use lazy::LazyLocalLlmProvider;
#[cfg(any(feature = "gguf", feature = "mlx"))]
pub use provider::LocalLlmProvider;
#[cfg(all(feature = "lifecycle", any(feature = "gguf", feature = "mlx")))]
pub use provider::ModelLease;
pub use {
    config::LocalLlmConfig,
    error::{Error, Result},
    moonkit_provider_setup::local::Backend,
    moonkit_providers::local::ChatTemplateHint,
};
