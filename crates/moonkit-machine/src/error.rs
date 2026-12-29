use {
    serde::{Deserialize, Serialize},
    std::io,
};

/// A guest operation or protocol check.
pub type Result<T, E = Error> = std::result::Result<T, E>;

/// Reasons a v1 guest can decline an operation. Unknown codes fail parsing.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Refusal {
    /// Posting input requires macOS Accessibility access.
    Accessibility,
    /// Capture requires macOS Screen Recording access.
    ScreenRecording,
    /// The guest desktop is still starting.
    NotReady,
    /// The agent lacks this operation.
    Unsupported,
    /// The guest rejected the request parameters.
    Invalid,
    /// Other failures, including refusals without a code.
    Failed,
}

/// Failures outside a completed command's exit status.
#[derive(Debug, thiserror::Error)]
pub enum Error {
    /// A partial exchange can leave the outcome unknown.
    #[error("Lost the connection to Sheprd Agent: {0}")]
    Io(#[from] io::Error),
    /// The encoded request or announced reply exceeds its body limit.
    #[error("A message of {0} bytes is past the limit")]
    TooLarge(usize),
    /// The top level must be an object, even for an empty acknowledgment.
    #[error("Expected a JSON object from Sheprd Agent")]
    InvalidEnvelope,
    /// JSON syntax, field type or missing required field.
    #[error("Sheprd Agent sent a reply this app cannot read")]
    Reply(#[from] serde_json::Error),
    /// A negative acknowledgment with the guest's diagnostic.
    #[error("Sheprd Agent refused: {message}")]
    Refused { refusal: Refusal, message: String },
    /// The caller's strict base64 decoder rejected the screenshot.
    #[error("Sheprd Agent sent a screenshot this app cannot read")]
    Picture(#[source] Box<dyn std::error::Error + Send + Sync>),
    /// The decoded header is invalid or disagrees with the reply.
    #[error("Sheprd Agent sent a screenshot that is not a PNG")]
    NotPng,
}
