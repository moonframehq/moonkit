use {
    acp::v1 as wire,
    serde::{Deserialize, Serialize},
};
pub(crate) const COMPACTED: &str = "compacted the conversation";
/// The `_meta` key the bridges' tags live under.
const KEY: &str = "herdr";

/// What the program sends a bridge to end an activity: `{"callId": "..."}`.
/// Only a bridge that reported the activity stoppable receives it, so an
/// ACP agent never does.
pub(crate) const STOP_METHOD: &str = "herdr/stop_activity";

/// What a bridge says about a call beyond ACP.
#[derive(Clone, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
pub(crate) struct Tag {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) activity: Option<Report>,
    /// The sub-agent call this call is a step of.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) parent: Option<String>,
}

/// A call's sub-agent or background shell, as of this message.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub(crate) struct Report {
    /// What it is doing now, such as a shell's latest status.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) detail: Option<String>,
    pub(crate) kind: ActivityKind,
    /// Its label when the call's title is not, such as a shell's command.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) label: Option<String>,
    #[serde(default)]
    pub(crate) state: ActivityState,
    /// The bridge can end it, from now on.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub(crate) stoppable: bool,
}

impl Report {
    pub(crate) fn new(kind: ActivityKind, state: ActivityState) -> Self {
        Self {
            detail: None,
            kind,
            label: None,
            state,
            stoppable: false,
        }
    }

    /// It runs, and the bridge can now end it.
    pub(crate) fn stoppable(kind: ActivityKind) -> Self {
        Self {
            stoppable: true,
            ..Self::new(kind, ActivityState::Running)
        }
    }
}

impl Tag {
    pub(crate) fn activity(report: Report) -> Self {
        Self {
            activity: Some(report),
            parent: None,
        }
    }

    /// The `_meta` that carries this tag.
    pub(crate) fn meta(&self) -> wire::Meta {
        let mut meta = wire::Meta::new();
        if let Ok(tag) = serde_json::to_value(self) {
            meta.insert(KEY.to_owned(), tag);
        }
        meta
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum ActivityKind {
    Subagent,
}
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum ActivityState {
    #[default]
    Running,
    Failed,
    Killed,
    Finished,
}
