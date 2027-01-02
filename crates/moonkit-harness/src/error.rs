use moonkit_llm::Error as ModelError;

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
