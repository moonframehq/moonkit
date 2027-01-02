//! What a store keeps about a session, apart from its runs and effects.

use {
    super::{
        ConversationId, Failure, Fingerprint, Generation, GenerationExhausted, Payload, QueueId,
        ResetGeneration, RunId, SubmissionId, TaskId, Terminal, ToolResult,
    },
    moonkit_time::UnixMillis,
    serde::{Deserialize, Serialize},
};

/// The record every commit of a session goes through.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Session {
    /// The one writer whose commits are accepted.
    pub generation: Generation,
    pub status: SessionStatus,
    /// Goes up by one with every commit that changes something. A viewer
    /// that sees a gap reads everything again.
    pub commits: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum SessionStatus {
    Open,
    /// Starts nothing until a person has reviewed it.
    Held {
        reason: HoldReason,
        since: UnixMillis,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[non_exhaustive]
pub enum HoldReason {
    /// The session's records are gone, and only its marker shows there were
    /// any. Nothing is left to continue, and actions that may have run can no
    /// longer be listed.
    DatabaseLost,
    /// History changed under a run.
    HeadChanged,
    /// A hard reset may have lost recent commits, so a missing record does
    /// not prove that nothing ran.
    MayHaveLostCommits,
    /// Stored records are missing, damaged or disagree.
    Records,
}

/// What a store learned from its marker about the commits before this open.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Continuity {
    /// The last state read is the last state committed.
    Intact,
    /// An open marker from another boot, one that disagrees with the records,
    /// or none that can be read. `marker` is the reset generation it holds,
    /// which can be ahead of records that were rolled back.
    MayHaveLostCommits { marker: Option<ResetGeneration> },
}

impl Session {
    /// A new session, with its first writer.
    #[must_use]
    pub fn created() -> Self {
        Self {
            generation: Generation::FIRST,
            status: SessionStatus::Open,
            commits: 0,
        }
    }

    /// The record a new writer commits before anything else, which shuts out
    /// the one before it.
    pub fn reopened(
        self,
        continuity: Continuity,
        at: UnixMillis,
    ) -> Result<Self, GenerationExhausted> {
        let generation = match continuity {
            Continuity::Intact => self.generation.next_writer()?,
            Continuity::MayHaveLostCommits { marker } => {
                self.generation.next_reset(marker.unwrap_or_default())?
            },
        };
        Ok(Self {
            generation,
            commits: self.commits.saturating_add(1),
            ..self.viewed(continuity, at)
        })
    }

    /// What a viewer shows before any writer has recorded the loss: held, but
    /// still under the old generation.
    #[must_use]
    pub fn viewed(self, continuity: Continuity, at: UnixMillis) -> Self {
        let status = match (continuity, self.status) {
            (Continuity::Intact, status)
            // Losing more commits does not bring the records back.
            | (
                Continuity::MayHaveLostCommits { .. },
                status @ SessionStatus::Held {
                    reason: HoldReason::DatabaseLost,
                    ..
                },
            ) => status,
            (
                Continuity::MayHaveLostCommits { .. },
                SessionStatus::Open | SessionStatus::Held { .. },
            ) => SessionStatus::Held {
                reason: HoldReason::MayHaveLostCommits,
                since: at,
            },
        };
        Self { status, ..self }
    }

    /// The first record of a session whose database is gone while its marker
    /// remains. It is held, so nothing takes it for a new one.
    ///
    /// Without a readable generation in the marker, this starts from `at` in
    /// milliseconds, past any count a session reaches, so that no earlier
    /// submission can match it.
    pub fn rebuilt(
        marker: Option<ResetGeneration>,
        at: UnixMillis,
    ) -> Result<Self, GenerationExhausted> {
        let unknown = || ResetGeneration::new(at.0.unsigned_abs());
        let last = marker.unwrap_or_else(unknown);
        Ok(Self {
            generation: Generation::FIRST.next_reset(last)?,
            status: SessionStatus::Held {
                reason: HoldReason::DatabaseLost,
                since: at,
            },
            commits: 1,
        })
    }
}

/// How many entries a conversation's log has. Each one moves it by one, so a
/// log has no gaps.
#[derive(
    Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize,
)]
#[serde(transparent)]
pub struct Head(pub u64);

impl Head {
    /// The head once `entries` more were added.
    #[must_use]
    pub fn after(self, entries: usize) -> Self {
        Self(self.0.saturating_add(entries as u64))
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Conversation {
    pub id: ConversationId,
    pub state: ConversationState,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum ConversationState {
    Live {
        head: Head,
        /// The run holding the one slot, parked and cancelling ones included.
        active: Option<RunId>,
        /// What the last [`Addition`](super::Addition) said about reading the
        /// log up to `head`. Small, whatever the log holds.
        log: Option<Payload>,
    },
    /// Kept so its id can never be used again.
    Deleted,
}

/// One record of a conversation's log. It never changes once written, and goes
/// only with its conversation.
///
/// This and the records below keep their payload apart, so that a store can
/// write the header in its own form and the bytes as they are.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Entry {
    pub header: EntryHeader,
    /// Written and read only by the driver.
    pub history: Payload,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct EntryHeader {
    pub conversation: ConversationId,
    /// The conversation's head once this was added.
    pub head: Head,
    pub run: RunId,
    /// Steering taken in with this and the other entries of its commit, which
    /// must not be sent again. Only the first of them lists it.
    pub steering: Vec<QueueId>,
}

/// Everything a new process needs to continue a run from its last step, apart
/// from the log. Each step replaces the one before.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Checkpoint {
    pub header: CheckpointHeader,
    /// Written and read only by the driver.
    pub state: Payload,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CheckpointHeader {
    pub run: RunId,
    /// The log this step was saved with. Later entries are not part of it.
    pub head: Head,
}

/// What is known about one call of a run's batch besides its
/// [`TaskState`](super::TaskState), kept apart so that settling one call does
/// not write the others again. There is at most one for each call, and it is
/// deleted in the commit that ends the batch, when the log has it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Kept {
    pub header: KeptHeader,
    pub payload: Payload,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct KeptHeader {
    pub run: RunId,
    pub task: TaskId,
    pub kind: KeptKind,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum KeptKind {
    /// The intent of a dispatch that turned out not to have happened, of a
    /// call that is [`Pending`](super::TaskState::Pending) again. The runner
    /// still counts what it used. Ignore it in any other state.
    Intent,
    /// A result. Of a call that is [`Open`](super::TaskState::Open) it is only
    /// what its host reported, and the model must never be told it.
    Success,
    Failure,
}

impl Kept {
    pub(super) fn result(run: RunId, task: TaskId, result: ToolResult) -> Self {
        let (kind, payload) = match result {
            ToolResult::Success(payload) => (KeptKind::Success, payload),
            ToolResult::Failure(payload) => (KeptKind::Failure, payload),
        };
        let header = KeptHeader { run, task, kind };
        Self { header, payload }
    }

    pub(super) fn intent(run: RunId, task: TaskId, payload: Payload) -> Self {
        let kind = KeptKind::Intent;
        let header = KeptHeader { run, task, kind };
        Self { header, payload }
    }
}

/// Proof that a submission was accepted, kept as long as its conversation.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Receipt {
    pub conversation: ConversationId,
    pub submission: SubmissionId,
    pub fingerprint: Fingerprint,
    pub run: RunId,
    pub state: ReceiptState,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum ReceiptState {
    Active,
    Settled(Outcome),
}

/// How a run ended, with its answer while that is kept.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Outcome {
    Completed(Answer),
    Failed(Failure),
    Cancelled,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Answer {
    Kept {
        answer: Payload,
        /// When it expires, or never.
        until: Option<UnixMillis>,
    },
    Expired,
}

impl Outcome {
    #[must_use]
    pub fn terminal(&self) -> Terminal {
        match self {
            Self::Completed(_) => Terminal::Completed,
            Self::Failed(failure) => Terminal::Failed(*failure),
            Self::Cancelled => Terminal::Cancelled,
        }
    }

    /// As seen at `now`: an answer past its time counts as expired even if
    /// nothing has removed it yet.
    #[must_use]
    pub fn at(self, now: UnixMillis) -> Self {
        match self {
            Self::Completed(Answer::Kept {
                until: Some(until), ..
            }) if until <= now => Self::Completed(Answer::Expired),
            Self::Completed(_) | Self::Failed(_) | Self::Cancelled => self,
        }
    }
}
