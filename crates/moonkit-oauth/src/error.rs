use serde::Deserialize;

/// Result of building a request or reading its reply.
pub type Result<T, E = Error> = std::result::Result<T, E>;

/// A JSON failure with its location and category. Deserializer messages
/// can quote credentials, so the original message must never be retained.
#[derive(Debug, thiserror::Error)]
#[error("JSON {category:?} error at line {line}, column {column}")]
pub struct JsonError {
    category: serde_json::error::Category,
    line: usize,
    column: usize,
}

impl From<serde_json::Error> for JsonError {
    fn from(error: serde_json::Error) -> Self {
        Self {
            category: error.classify(),
            line: error.line(),
            column: error.column(),
        }
    }
}

/// Why a sign-in or a token request failed. Transport errors stay with the app.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum Error {
    /// A client ID or secret that no server would have given.
    #[error("these are not the credentials of a registered app")]
    Client,
    /// Registration requires authentication the app cannot send in a form.
    #[error("unsupported token endpoint authentication method")]
    Authentication,
    /// A download of Google's for something else than a desktop app.
    #[error("this file is not a desktop app's OAuth client")]
    ClientFile(#[source] JsonError),
    /// The server says it is another one than was asked.
    #[error("the sign-in server is not the expected one")]
    Issuer,
    /// An address that is not `https`, or not one at all.
    #[error("the sign-in server gave an address that can't be used")]
    Address,
    /// An extra parameter that the sign-in sets itself.
    #[error("a reserved or duplicate OAuth parameter was supplied")]
    Parameter,
    /// A service identifier is relative, malformed or has a fragment.
    #[error("expected an absolute resource URI without a fragment")]
    ResourceUri,
    /// A token was requested for a resource outside the sign-in's selection.
    #[error("the resource was not requested at sign-in")]
    Resource,
    /// A callback path or port the app cannot listen on.
    #[error("the callback address can't be used")]
    Redirect,
    /// A client file or successful reply exceeded [`crate::MAX_JSON_BYTES`].
    #[error("OAuth JSON input exceeded the size limit")]
    TooLarge,
    /// A successful reply that is not what the protocol asks for.
    #[error("the sign-in server's reply can't be read")]
    Reply(#[source] JsonError),
    /// Tokens of a kind other than `Bearer`, or without one.
    #[error("the sign-in server gave no usable token")]
    Token,
    /// The user, or the server, left out some of what was asked for.
    #[error("the sign-in does not cover everything the app needs")]
    Scope,
    /// Access would end with the first token, so the user would be asked again
    /// each hour.
    #[error("the sign-in would not last")]
    NotLasting,
    /// A refresh token may have been consumed. Discard it and sign in again.
    #[error("refresh outcome unknown, the old refresh token cannot be reused")]
    RefreshUncertain(#[source] Box<Error>),
    /// The server refused.
    #[error("the sign-in server refused (HTTP {status}): {refusal}")]
    Refused {
        /// HTTP status supplied by the app.
        status: u16,
        /// Why, as far as it said so.
        refusal: Refusal,
    },
}

impl Error {
    /// Whether this failure requires a new sign-in. A false result does not
    /// authorize retries. Use [`crate::Grant::refreshed`] for refresh responses.
    pub fn needs_sign_in(&self) -> bool {
        matches!(
            self,
            Self::Refused {
                refusal: Refusal::InvalidGrant,
                ..
            } | Self::Scope
                | Self::NotLasting
                | Self::RefreshUncertain(_)
        )
    }

    pub(crate) fn refused(status: u16, body: &[u8]) -> Self {
        #[derive(Deserialize)]
        struct Failure {
            error: String,
        }
        let refusal = crate::input::json::<Failure>(body, Self::Reply)
            .map_or(Refusal::Unknown, |failure| Refusal::from(&*failure.error));
        Self::Refused { status, refusal }
    }
}

/// The `error` codes of RFC 6749 that an app treats differently. What a server
/// adds in words is not kept: anyone could have written it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
#[non_exhaustive]
pub enum Refusal {
    /// The user, or an administrator, said no.
    #[error("access was denied")]
    AccessDenied,
    /// The app is unknown there, or its secret is wrong.
    #[error("the app is not registered there")]
    InvalidClient,
    /// The code or refresh token is used, expired or taken back.
    #[error("the sign-in is no longer valid")]
    InvalidGrant,
    /// The app may not ask for this.
    #[error("the app may not ask for this access")]
    InvalidScope,
    /// A fault that may pass.
    #[error("the server is not available right now")]
    Unavailable,
    /// Anything else.
    #[error("it gave no known reason")]
    Unknown,
}

impl From<&str> for Refusal {
    fn from(code: &str) -> Self {
        match code {
            "access_denied" => Self::AccessDenied,
            "invalid_client" | "unauthorized_client" => Self::InvalidClient,
            "invalid_grant" => Self::InvalidGrant,
            "invalid_scope" => Self::InvalidScope,
            "server_error" | "temporarily_unavailable" => Self::Unavailable,
            _ => Self::Unknown,
        }
    }
}
