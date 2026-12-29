use serde_json::Value;

/// Result of building a request or reading its reply.
pub type Result<T, E = Error> = std::result::Result<T, E>;

/// Failures at the API boundary. Transport errors stay with the caller.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum Error {
    /// An identifier cannot be used as a single sandbox path segment.
    #[error("invalid Daytona sandbox ID")]
    InvalidId,
    /// A syntactically valid image creation reply lacked a string ID.
    #[error("missing sandbox ID in Daytona create response")]
    MissingId,
    /// JSON encoding or decoding failed, including a wrong response shape.
    #[error("invalid Daytona JSON")]
    Json(#[from] serde_json::Error),
    /// The API rejected authentication (401).
    #[error("Daytona authentication failed")]
    Authentication,
    /// The caller lacks permission (403).
    #[error("Daytona access forbidden")]
    Forbidden,
    /// Reading an individual sandbox returned 404.
    #[error("Daytona sandbox no longer exists")]
    Deleted,
    /// Any other rejected response, including redirects.
    #[error("Daytona returned HTTP {code}")]
    Status {
        /// HTTP status supplied by the caller.
        code: u16,
        /// Untrusted provider message, limited to 300 characters.
        message: Option<String>,
    },
}

impl Error {
    pub(crate) fn rejected(code: u16, body: &[u8]) -> Self {
        match code {
            401 => Self::Authentication,
            403 => Self::Forbidden,
            _ => Self::Status {
                code,
                message: message(body),
            },
        }
    }
}

fn message(body: &[u8]) -> Option<String> {
    #[derive(serde::Deserialize)]
    struct Failure {
        message: Value,
    }
    let Failure { message } = serde_json::from_slice(body).ok()?;
    let raw = match message {
        Value::String(s) => s,
        Value::Array(parts) => parts
            .iter()
            .filter_map(Value::as_str)
            .collect::<Vec<_>>()
            .join("; "),
        Value::Null | Value::Bool(_) | Value::Number(_) | Value::Object(_) => return None,
    };
    let line: String = raw
        .chars()
        .take(300)
        .map(|ch| {
            if ch.is_control() || matches!(ch, '\u{2028}' | '\u{2029}') {
                ' '
            } else {
                ch
            }
        })
        .collect();
    let line = line.trim();
    (!line.is_empty()).then(|| line.to_owned())
}
