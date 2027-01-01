//! Model catalogs, capability inference and wire protocols extracted from Moltis.
//! See LICENSE-MOLTIS.md for the upstream notice.
//!
//! The default build includes catalogs and pure discovery helpers. The `http`
//! feature adds `Endpoint` and `Provider` for JSON and SSE. The `websocket`
//! feature adds pooled Responses connections and opt-in SSE fallback. Hosts
//! supply credentials and a Tokio runtime and cancel by dropping streams.
//!
//! `provider-genai` adds the GenAI client and its explicit adapter selector.
//! `provider-async-openai` adds async-openai Chat Completions. Both SDK
//! adapters accept text and inline images and reject native tool requests.
//!
//! Select the preset by its built-in ID. Keep the user-facing alias separate
//! from the wire format and pass a versioned API root. A model listing
//! checks visibility. Hosts can separately authorize an inference probe
//! and apply the timeout returned by `LlmProvider::probe_timeout`.
//!
//! ```no_run
//! # #[cfg(feature = "http")]
//! # async fn example() -> Result<(), Box<dyn std::error::Error>> {
//! use futures_util::StreamExt;
//! use moonkit_llm::{ChatMessage, LlmProvider, StreamEvent};
//! use moonkit_providers::Endpoint;
//!
//! let endpoint = Endpoint::new("local", "http://127.0.0.1:1234/v1", None)?;
//! let model = endpoint.model("local-chat");
//! let mut events = model.stream(vec![ChatMessage::user("Hello")]);
//! while let Some(event) = events.next().await {
//!     match event {
//!         StreamEvent::Delta(text) => print!("{text}"),
//!         StreamEvent::Error(error) => return Err(error.into()),
//!         StreamEvent::Done(_) => break,
//!         _ => {}
//!     }
//! }
//! # Ok(()) }
//! ```

// keep-sorted start
mod catalog;
pub mod catalogs;
mod discovered_model;
mod error;
#[cfg(feature = "http")]
mod http;
pub mod local;
mod model_capabilities;
mod model_id;
#[cfg(feature = "http")]
mod openai_compat;
// keep-sorted end

#[cfg(feature = "http")]
pub use http::{
    Endpoint, Protocol, Provider, Transport,
    image::{GeneratedImage, ImageGenerationRequest, ImageGenerationResult},
};
pub use {
    catalog::{default_model_catalog, parse_models_payload},
    discovered_model::*,
    error::{Error, Result},
    model_capabilities::*,
    model_id::{namespaced_model_id, raw_model_id, split_reasoning_suffix},
};

#[cfg(feature = "provider-async-openai")]
pub use http::sdk::async_openai::AsyncOpenAiProvider;
#[cfg(feature = "provider-genai")]
pub use http::sdk::genai::{GenaiAdapter, GenaiProvider};
