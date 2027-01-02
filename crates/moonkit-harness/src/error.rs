use moonkit_llm::{Error as ModelError, ProviderIdentity, ToolRegistryMode};

/// Result of running a turn or applying a host policy.
pub type Result<T, E = Error> = std::result::Result<T, E>;

/// Terminal failures. Keep any partial transcript visibly interrupted.
#[derive(Debug, Clone, thiserror::Error)]
#[non_exhaustive]
pub enum Error {
    #[error("turn cancelled")]
    Cancelled,
    #[error("turn timed out")]
    Timeout,
    #[error("turn blocked by host policy: {0}")]
    Blocked(String),
    /// A host policy rejection whose concrete cause the host needs to recover.
    /// Like `Blocked`, it stops the turn and never permits fallback.
    #[error("turn blocked by host policy: {0}")]
    HostBlocked(#[source] std::sync::Arc<dyn std::error::Error + Send + Sync>),
    #[error("iteration limit reached ({0})")]
    IterationLimit(usize),
    #[error("invalid tool configuration: {0}")]
    InvalidTools(String),
    #[error("provider cannot accept images")]
    VisionUnsupported,
    #[error(transparent)]
    Provider(#[from] moonkit_llm::Error),
    /// Output began or delivery is uncertain, even if no token reached
    /// the UI. Never automatically reissue this request or turn.
    #[error("response interrupted: {0}")]
    Interrupted(#[source] moonkit_llm::Error),
    /// These calls may have run, and nobody knows how they ended. Only a
    /// recorded run stops for them. Every other call of the batch has either
    /// settled or never started.
    #[error("tool calls may have run: {}", call_ids.join(", "))]
    Uncertain { call_ids: Vec<String> },
    /// A saved run cannot continue. Nothing was dispatched.
    #[error(transparent)]
    State(#[from] StateError),
}

/// Why a [crate::RunState] cannot be read, or cannot continue with the
/// supplied [crate::Turn].
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[non_exhaustive]
pub enum StateError {
    #[error("unsupported run state version {0}")]
    UnsupportedVersion(u64),
    /// Carries only the position. The decoder's own message can quote
    /// private conversation text.
    #[error("malformed run state at line {line}, column {column}")]
    Malformed { line: usize, column: usize },
    #[error("run state could not be encoded")]
    Encode,
    #[error("run state refers to data it does not hold")]
    Inconsistent,
    /// The log is not the one the state was saved with. It may be longer,
    /// shorter, reordered or from another run.
    #[error("the transcript is not the one the run was saved with")]
    TranscriptMismatch,
    /// The saved step has no open call with this ID.
    #[error("no saved tool call has the id {call_id}")]
    UnknownCall { call_id: String },
    #[error("tool call {call_id} was settled twice")]
    SettledTwice { call_id: String },
    /// Find out how it ended first. See [crate::SettledTool::resolved].
    #[error("tool call {call_id} may have run")]
    UncertainCall { call_id: String },
    /// The saved conversation already holds the prompt. Leave
    /// [crate::Turn::messages] empty, so it cannot be inserted twice.
    #[error("a resumed turn must not supply messages")]
    MessagesSupplied,
    #[error("the run was saved with {saved:?} tool registration")]
    RegistryMode { saved: ToolRegistryMode },
    /// Part of the saved history is private to this destination. Equal
    /// identities mean that the endpoint or account behind them changed.
    #[error("provider {slot} is not the one that owns the saved history")]
    Destination {
        /// Zero is [crate::Turn::provider], then the fallbacks in order.
        slot: usize,
        saved: ProviderIdentity,
        supplied: Option<ProviderIdentity>,
    },
}

impl StateError {
    pub(crate) fn malformed(error: serde_json::Error) -> Self {
        Self::Malformed {
            line: error.line(),
            column: error.column(),
        }
    }
}

impl Error {
    /// Whether the failed request may move to an approved destination.
    /// A host routing whole turns must also rule out earlier output or
    /// side effects, including tools and auxiliary calls.
    #[must_use]
    pub fn allows_fallback(&self) -> bool {
        matches!(self, Self::Provider(error) if can_route(error))
    }

    pub(crate) fn request(error: ModelError) -> Self {
        if matches!(error, ModelError::Cancelled) {
            return Self::Cancelled;
        }
        if ambiguous(&error) {
            return Self::Interrupted(error);
        }
        Self::Provider(error)
    }
}

pub(crate) fn can_route(error: &ModelError) -> bool {
    matches!(
        error,
        ModelError::NotSent
            | ModelError::RateLimited { .. }
            | ModelError::Authentication
            | ModelError::QuotaExceeded
            | ModelError::PermissionDenied
            | ModelError::ModelNotFound
            | ModelError::Http {
                status: 401 | 403 | 429
            }
    )
}

// Even a silent connection can have delivered the entire prompt. Require
// positive evidence of non-delivery, rejection or local validation failure.
// New transport errors fail closed until their semantics are known.
pub(crate) fn ambiguous(error: &ModelError) -> bool {
    !can_route(error)
        && !matches!(
            error,
            ModelError::Http {
                status: 400 | 402 | 404 | 405 | 413 | 415 | 422
            } | ModelError::ContextLengthExceeded
                | ModelError::Cancelled
                | ModelError::InvalidRequest(_)
                | ModelError::UnsupportedTools { .. }
                | ModelError::UnsupportedToolChoice { .. }
                | ModelError::EmptyToolName
                | ModelError::InactiveTool { .. }
                | ModelError::UnknownReasoningEffort(_)
        )
}
