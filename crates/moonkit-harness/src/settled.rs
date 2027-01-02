//! One tool call on its own: what is about to run, and how it ended. Both
//! can outlive the process, so a batch can continue where it stopped.
use std::{borrow::Cow, fmt, time::Duration};

use {
    moonkit_llm::{ContentPart, ToolCall},
    serde::{Deserialize, Serialize},
    serde_json::{Value, json},
};

use crate::{
    Host, StateError, ToolExecution, ToolOutcome,
    child::Tally,
    registry::Activation,
    state::{decode, encode},
};

/// What is known about a call's action, apart from what the model is told.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Certainty {
    /// It certainly did not run.
    NotDispatched,
    /// It certainly ran to its end, whether it succeeded or failed.
    Completed,
    /// It may have run. Nothing may build on it until someone finds out.
    Uncertain,
}

/// A tool's outcome with what its host knows about the action.
#[derive(Clone, Debug, PartialEq)]
pub struct ToolReport {
    pub outcome: ToolOutcome,
    pub certainty: Certainty,
}

impl From<ToolOutcome> for ToolReport {
    fn from(outcome: ToolOutcome) -> Self {
        Self {
            outcome,
            certainty: Certainty::Completed,
        }
    }
}

/// What the run had used when a call was recorded. Every figure is a running
/// total, so merging the same one again changes nothing.
#[derive(Clone, Serialize, Deserialize)]
pub(super) struct Spent {
    pub active: Duration,
    pub children: Tally,
}

/// An approved call, recorded just before it runs. If no [SettledTool]
/// follows, the call is uncertain. Private, like [crate::RunState].
#[derive(Clone, Serialize, Deserialize)]
pub struct ToolIntent<'a> {
    pub(super) version: u64,
    pub(super) call: Cow<'a, ToolCall>,
    pub(super) arguments: Cow<'a, Value>,
    pub(super) spent: Spent,
}

impl<'a> ToolIntent<'a> {
    /// The model's call as it enters history, without provider metadata.
    #[must_use]
    pub fn call(&self) -> &ToolCall {
        &self.call
    }

    /// What the tool receives, after [Host::before_tool_call]. It can hold
    /// private host context. Never show it to the model.
    #[must_use]
    pub fn arguments(&self) -> &Value {
        &self.arguments
    }

    pub fn to_vec(&self) -> Result<Vec<u8>, StateError> {
        encode(self)
    }

    /// The call certainly never started. Everything else may have run, so this
    /// needs proof: [crate::RunRecorder::tool_intended] did not return `Ok`.
    #[must_use]
    pub fn not_dispatched(self) -> SettledTool<'a> {
        SettledTool {
            version: self.version,
            call: self.call,
            reply: Cow::Owned(Reply::not_dispatched()),
            spent: self.spent,
        }
    }

    /// The process stopped before this call settled. Find out how it ended
    /// and add that with [SettledTool::resolved].
    #[must_use]
    pub fn interrupted(self) -> SettledTool<'a> {
        SettledTool {
            version: self.version,
            call: self.call,
            reply: Cow::Owned(Reply {
                certainty: Certainty::Uncertain,
                ..Reply::from(ToolOutcome::Failure("Tool was interrupted".into()))
            }),
            spent: self.spent,
        }
    }
}

impl ToolIntent<'static> {
    /// Read what [ToolIntent::to_vec] wrote.
    pub fn from_slice(bytes: &[u8]) -> Result<Self, StateError> {
        decode(bytes)
    }
}

/// How one call ended, before [Host::tool_result_persist] sees it. Give it
/// back with [crate::RunState::settle]. Private, like [crate::RunState].
#[derive(Clone, Serialize, Deserialize)]
pub struct SettledTool<'a> {
    pub(super) version: u64,
    /// Name and arguments also feed the loop detector.
    pub(super) call: Cow<'a, ToolCall>,
    pub(super) reply: Cow<'a, Reply>,
    pub(super) spent: Spent,
}

impl SettledTool<'_> {
    /// The model's call as it enters history, without provider metadata.
    #[must_use]
    pub fn call(&self) -> &ToolCall {
        &self.call
    }

    #[must_use]
    pub fn certainty(&self) -> Certainty {
        self.reply.certainty
    }

    /// The failure shown to the model, if it is one.
    #[must_use]
    pub fn error(&self) -> Option<&str> {
        self.reply.status.error()
    }

    pub fn to_vec(&self) -> Result<Vec<u8>, StateError> {
        encode(self)
    }

    /// Replace the result with what a lookup or a person established.
    #[must_use]
    pub fn resolved(self, outcome: ToolOutcome) -> Self {
        Self {
            reply: Cow::Owned(outcome.into()),
            ..self
        }
    }
}

impl SettledTool<'static> {
    /// Read what [SettledTool::to_vec] wrote.
    pub fn from_slice(bytes: &[u8]) -> Result<Self, StateError> {
        decode(bytes)
    }
}

impl fmt::Debug for ToolIntent<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ToolIntent")
            .field("id", &self.call.id)
            .field("tool", &self.call.name)
            .finish_non_exhaustive()
    }
}

impl fmt::Debug for SettledTool<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SettledTool")
            .field("id", &self.call.id)
            .field("tool", &self.call.name)
            .field("certainty", &self.reply.certainty)
            .finish_non_exhaustive()
    }
}

#[derive(Clone, Serialize, Deserialize)]
pub(super) enum Status {
    Rejected(String),
    Failed(String),
    /// The tool returned a value that says it failed.
    LogicalFailure(String),
    Success,
}

impl Status {
    pub fn error(&self) -> Option<&str> {
        match self {
            Self::Rejected(error) | Self::Failed(error) | Self::LogicalFailure(error) => {
                Some(error)
            },
            Self::Success => None,
        }
    }
}

/// The batch keeps the host's original values until every call has settled.
#[derive(Clone, Serialize, Deserialize)]
pub(super) struct Reply {
    pub activation: Option<Activation>,
    pub status: Status,
    pub envelope: Value,
    pub image: Option<ContentPart>,
    pub certainty: Certainty,
}

impl Reply {
    pub fn rejected(error: String) -> Self {
        Self {
            activation: None,
            envelope: json!({"error": error}),
            status: Status::Rejected(error),
            image: None,
            certainty: Certainty::NotDispatched,
        }
    }

    /// For a call that was about to run when its turn ended.
    pub fn not_dispatched() -> Self {
        Self::rejected("Tool did not run because the turn ended".into())
    }

    pub async fn report(&self, host: &dyn Host, call: &ToolCall) {
        let execution = match &self.status {
            Status::Rejected(_) => return,
            Status::Failed(error) => ToolExecution::Error(error),
            Status::LogicalFailure(_) => ToolExecution::LogicalFailure(&self.envelope["result"]),
            Status::Success => ToolExecution::Success(&self.envelope["result"]),
        };
        host.after_tool_call(call, execution).await;
    }
}

impl From<ToolOutcome> for Reply {
    fn from(outcome: ToolOutcome) -> Self {
        let (value, image) = match outcome {
            ToolOutcome::Failure(error) => {
                return Self {
                    activation: None,
                    envelope: json!({"error": error}),
                    status: Status::Failed(error),
                    image: None,
                    certainty: Certainty::Completed,
                };
            },
            ToolOutcome::Success(value) => (value, None),
            ToolOutcome::Image { media_type, data } => (
                Value::from("The latest image is attached after tool results."),
                Some(ContentPart::Image { media_type, data }),
            ),
        };
        // A tool can return a structured failure without raising an error.
        // Preserve that value for both the observer and the persistence hook.
        let status = if !value["error"].is_null() {
            Status::LogicalFailure(
                value["error"]
                    .as_str()
                    .map_or_else(|| value["error"].to_string(), str::to_owned),
            )
        } else if value["success"] == false {
            Status::LogicalFailure("tool returned success: false".into())
        } else {
            Status::Success
        };
        Self {
            activation: None,
            status,
            envelope: Value::Object(serde_json::Map::from_iter([("result".into(), value)])),
            image,
            certainty: Certainty::Completed,
        }
    }
}
