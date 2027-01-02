//! Tool attempts that may have changed something outside the conversation.

use {
    super::{ConversationId, EffectId, Generation, Payload, RunId, TaskId},
    moonkit_time::UnixMillis,
    serde::{Deserialize, Serialize},
};

/// What is known about an action, apart from what the model is told. A
/// timeout is a failure to the model while the action stays `Uncertain`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum EffectState {
    /// It certainly did not run.
    NotDispatched,
    /// It certainly ran to its end, whether it succeeded or failed.
    Completed,
    /// It may have run. Nothing may build on it until someone finds out.
    Uncertain,
}

/// What a tool call gives the model.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum ToolResult {
    Success(Payload),
    Failure(Payload),
}

/// How a dispatched tool call ended, as its host saw it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ToolOutcome {
    pub result: ToolResult,
    pub effect: EffectState,
}

/// What the person reviewing is told ran. Shown and journaled, so never put
/// file contents, arguments or credentials in it.
///
/// Cut short to [`MAX_ACTION_BYTES`], so a long one cannot fill the journal.
/// The [`Intent::evidence`] has the whole call.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(from = "UncheckedAction")]
pub struct Action {
    tool: String,
    target: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct UncheckedAction {
    tool: String,
    target: Option<String>,
}

impl From<UncheckedAction> for Action {
    fn from(action: UncheckedAction) -> Self {
        Self::new(action.tool, action.target)
    }
}

impl Action {
    /// `target` is the file, server or address acted on, when there is one.
    #[must_use]
    pub fn new(tool: impl Into<String>, target: Option<String>) -> Self {
        let tool = shortened(tool.into(), MAX_TOOL_BYTES);
        let target = target.map(|target| shortened(target, MAX_ACTION_BYTES - tool.len()));
        Self { tool, target }
    }

    #[must_use]
    pub fn tool(&self) -> &str {
        &self.tool
    }

    /// The file, server or address acted on, when there is one.
    #[must_use]
    pub fn target(&self) -> Option<&str> {
        self.target.as_deref()
    }

    fn bytes(&self) -> usize {
        self.tool.len() + self.target.as_ref().map_or(0, String::len)
    }
}

/// At most `max` bytes of `text`, and a sign if that is not all of it.
fn shortened(mut text: String, max: usize) -> String {
    const CUT: char = '…';
    if text.len() <= max {
        return text;
    }
    text.truncate(text.floor_char_boundary(max - CUT.len_utf8()));
    text.push(CUT);
    text
}

/// Whether policy lets an interrupted call run again without asking. Decide
/// it from the tool's policy, never from its name.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum Replay {
    /// A read: running it again changes nothing.
    Allowed,
    Never,
}

/// What is recorded before a tool runs.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Intent {
    pub effect: EffectId,
    pub action: Action,
    pub replay: Replay,
    /// The effective arguments after private host rewrites, and whatever
    /// reconciling this tool needs, such as a file's digest before and after.
    pub evidence: Payload,
}

/// One dispatched attempt at a tool. It outlives its run while uncertain.
///
/// Every commit reads all open ones, so this holds only what the rules need.
/// The [`Intent::evidence`] can be large and is kept apart. Read it with
/// [`StoreReader::evidence`](super::StoreReader::evidence).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Effect {
    pub id: EffectId,
    pub conversation: ConversationId,
    pub run: RunId,
    pub task: TaskId,
    pub action: Action,
    pub replay: Replay,
    pub status: EffectStatus,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum EffectStatus {
    /// Dispatched by `writer`, which has not reported back. To any other
    /// writer it was interrupted, which is uncertain.
    InFlight {
        writer: Generation,
    },
    Uncertain {
        since: UnixMillis,
    },
    Settled {
        found: Found,
        by: Evidence,
        at: UnixMillis,
    },
    /// A replayable read whose outcome no longer matters, because it runs
    /// again, its run ended, or the model was told that it failed.
    Retired {
        at: UnixMillis,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Found {
    Done,
    NotDone,
}

/// Who established how an effect ended.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Evidence {
    /// The host that ran the tool saw it end.
    Host,
    /// The service was asked, by an identity that cannot be mistaken.
    Lookup,
    /// A person checked this effect.
    Person,
}

/// The [`Intent::evidence`] of one effect, for as long as that is open.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EffectEvidence {
    pub effect: EffectId,
    pub payload: Payload,
}

/// What a lookup or a person found out about one uncertain effect.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Finding {
    /// The action happened. The model gets `result`, which replaces what it
    /// would have been told while this was uncertain.
    Done { result: ToolResult },
    /// It did not happen, so the call may be attempted again under the
    /// policy and approval of that moment.
    NotDone,
}

impl Effect {
    /// Whether nothing has settled it: what a store returns as open.
    #[must_use]
    pub fn is_open(&self) -> bool {
        match self.status {
            EffectStatus::InFlight { .. } | EffectStatus::Uncertain { .. } => true,
            EffectStatus::Settled { .. } | EffectStatus::Retired { .. } => false,
        }
    }

    /// Whether `writer` is running it now.
    #[must_use]
    pub fn in_flight(&self, writer: Generation) -> bool {
        self.status == EffectStatus::InFlight { writer }
    }

    /// A read another writer left unfinished, which may simply run again.
    #[must_use]
    pub fn is_interrupted_read(&self, writer: Generation) -> bool {
        match (self.status, self.replay) {
            (EffectStatus::InFlight { writer: by }, Replay::Allowed) => by != writer,
            (EffectStatus::InFlight { .. }, Replay::Never)
            | (
                EffectStatus::Uncertain { .. }
                | EffectStatus::Settled { .. }
                | EffectStatus::Retired { .. },
                Replay::Allowed | Replay::Never,
            ) => false,
        }
    }

    /// Whether nothing may be dispatched in the session until this effect is
    /// resolved.
    #[must_use]
    pub fn blocks(&self, writer: Generation) -> bool {
        self.is_open() && !self.in_flight(writer) && !self.is_interrupted_read(writer)
    }

    /// Whether a store must sync this record's [`JournalEntry`] before its
    /// commit returns.
    #[must_use]
    pub fn needs_journal(&self) -> bool {
        self.is_open() && self.replay == Replay::Never
    }
}

/// The most open effects the action journal holds.
pub const MAX_JOURNAL_ENTRIES: usize = 64;

/// The most bytes their tools and targets take together.
pub const MAX_JOURNAL_BYTES: usize = 16 * 1024;

/// The most bytes the tool and target of one [`Action`] take together. The
/// journal holds as many of these as the runner runs at once by default.
pub const MAX_ACTION_BYTES: usize = MAX_JOURNAL_BYTES / 8;

/// The part of [`MAX_ACTION_BYTES`] that the tool may take.
const MAX_TOOL_BYTES: usize = 256;

/// What the synced action journal keeps of an effect. After a hard reset it
/// may be all that is left of the run.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct JournalEntry {
    pub effect: EffectId,
    pub conversation: ConversationId,
    pub run: RunId,
    pub task: TaskId,
    pub action: Action,
}

impl From<&Effect> for JournalEntry {
    fn from(effect: &Effect) -> Self {
        Self {
            effect: effect.id.clone(),
            conversation: effect.conversation.clone(),
            run: effect.run.clone(),
            task: effect.task.clone(),
            action: effect.action.clone(),
        }
    }
}

impl JournalEntry {
    /// What it counts toward [`MAX_JOURNAL_BYTES`].
    #[must_use]
    pub fn bytes(&self) -> usize {
        self.action.bytes()
    }

    /// The effect to put back when the reset lost its record.
    #[must_use]
    pub fn into_uncertain(self, since: UnixMillis) -> Effect {
        Effect {
            id: self.effect,
            conversation: self.conversation,
            run: self.run,
            task: self.task,
            action: self.action,
            replay: Replay::Never,
            status: EffectStatus::Uncertain { since },
        }
    }
}
