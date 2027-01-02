//! Identities. Each has its own type, so a queue row can never be taken for
//! the submission or the run it became.

use {
    serde::{Deserialize, Serialize},
    std::{fmt, str::FromStr},
};

/// Longest id accepted, in bytes.
pub const MAX_ID_BYTES: usize = 128;

#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
pub enum InvalidId {
    #[error("An id must not be empty")]
    Empty,
    #[error("An id must fit in {MAX_ID_BYTES} bytes, not {0}")]
    TooLong(usize),
    #[error("An id must not contain control characters")]
    Control,
}

fn check(id: &str) -> Result<(), InvalidId> {
    if id.is_empty() {
        return Err(InvalidId::Empty);
    }
    if id.len() > MAX_ID_BYTES {
        return Err(InvalidId::TooLong(id.len()));
    }
    if id.chars().any(char::is_control) {
        return Err(InvalidId::Control);
    }
    Ok(())
}

macro_rules! ids {
    ($($(#[$doc:meta])* $name:ident;)*) => {$(
        $(#[$doc])*
        #[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
        #[serde(into = "String", try_from = "String")]
        pub struct $name(String);

        impl $name {
            /// A new random id.
            #[must_use]
            pub fn random() -> Self {
                Self(uuid::Uuid::new_v4().to_string())
            }

            #[must_use]
            pub fn as_str(&self) -> &str {
                &self.0
            }
        }

        impl FromStr for $name {
            type Err = InvalidId;

            fn from_str(id: &str) -> Result<Self, InvalidId> {
                check(id)?;
                Ok(Self(id.to_owned()))
            }
        }

        impl TryFrom<String> for $name {
            type Error = InvalidId;

            fn try_from(id: String) -> Result<Self, InvalidId> {
                check(&id)?;
                Ok(Self(id))
            }
        }

        impl From<$name> for String {
            fn from(id: $name) -> Self {
                id.0
            }
        }

        impl fmt::Display for $name {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str(&self.0)
            }
        }
    )*};
}

ids! {
    // keep-sorted start block=yes
    /// One line of history, with at most one active run.
    ConversationId;
    /// One attempt at a tool, which may have changed something outside.
    /// Mint a new one for every attempt and never use one twice.
    EffectId;
    /// An editable row waiting in a client. Editing it keeps this id.
    QueueId;
    /// One accepted submission being worked on, across any number of workers.
    RunId;
    /// A session within its profile and workspace.
    SessionId;
    /// One frozen input. A retry reuses it; an edited prompt needs a new one.
    SubmissionId;
    /// One tool call of a run.
    TaskId;
    /// What an external signal is matched by.
    WaitKey;
    // keep-sorted end
}
