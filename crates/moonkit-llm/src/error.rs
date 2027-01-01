use std::{sync::Arc, time::Duration};

/// Result of a model request or configuration check.
pub type Result<T, E = Error> = std::result::Result<T, E>;

/// Failures shared by providers and runners. Keep credentials, request bodies,
/// and unfiltered remote diagnostics out of messages and error sources.
#[derive(Clone, Debug, thiserror::Error)]
#[non_exhaustive]
pub enum Error {
    #[error("authentication failed")]
    Authentication,
    #[error("model access denied")]
    PermissionDenied,
    #[error("model not found")]
    ModelNotFound,
    #[error("provider rate limit reached")]
    RateLimited { retry_after: Option<Duration> },
    #[error("provider quota exhausted")]
    QuotaExceeded,
    /// Rejected before generation. The runner may compact and resubmit.
    #[error("context window exceeded")]
    ContextLengthExceeded,
    /// The provider exhausted its context after accepting the request.
    /// Keep partial output and never compact and resubmit automatically.
    #[error("response interrupted because the context window was exceeded")]
    ContextLengthInterrupted,
    #[error("provider unavailable")]
    Unavailable,
    /// Connection setup failed before any inference request was sent.
    /// A bounded retry is safe with respect to duplicate delivery.
    #[error("model request could not be sent")]
    NotSent,
    /// The provider may already have processed or billed the request.
    /// Never retry, fail over or compact and resubmit automatically.
    #[error("model request may have been processed but no complete response was received")]
    DeliveryUnknown,
    #[error("request timed out")]
    Timeout,
    #[error("request cancelled")]
    Cancelled,
    #[error("stream ended before completion")]
    UnexpectedEof,
    #[error("provider returned no output")]
    EmptyStream,
    #[error("transport failed")]
    Transport(#[source] Arc<dyn std::error::Error + Send + Sync>),
    #[error("invalid response: {0}")]
    Protocol(String),
    #[error("invalid request: {0}")]
    InvalidRequest(String),
    #[error("provider returned HTTP {status}")]
    Http { status: u16 },
    #[error("provider {provider} does not support streaming tools")]
    UnsupportedTools { provider: String },
    #[error("provider {provider} does not support forced tool_choice")]
    UnsupportedToolChoice { provider: String },
    #[error("forced tool_choice requires a non-empty name")]
    EmptyToolName,
    #[error("forced tool_choice `{name}` must be included in active_tools")]
    InactiveTool { name: String },
    #[error("unknown reasoning effort: {0}")]
    UnknownReasoningEffort(String),
}
