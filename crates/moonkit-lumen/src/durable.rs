//! Runs that outlive the worker executing them.
//!
//! A [`Submission`] is frozen before it is first sent, admitted once and
//! becomes a [`Run`]. Every step of the run is one [`Transition`], which a
//! store commits whole or not at all, so a new process always continues from
//! a legal step.
//!
//! The rules live in [`decide`], a pure function of the saved records, the
//! time and the transition. A store loads the records, calls it and writes
//! what it returns. It makes no decision itself, so every store behaves the
//! same, and the `store-tests` feature exports `conformance` to prove it.
//!
//! - [`Store`], [`StoreReader`] and [`StoreWriter`] are what a database
//!   implements. They block.
//! - [`Sessions`], [`ReadSession`] and [`WriteSession`] are what a driver
//!   holds. They are async and own the blocking side, so disk work cannot
//!   reach a runtime thread.
//! - [`MemoryStore`] is for tests and prototypes.
//! - [`Driver`] connects one run to `moonkit-harness`.
//!
//! [`Payload`]s, including the runner's state, are opaque to all but the
//! driver.

#[cfg(any(test, feature = "store-tests"))]
pub mod conformance;
mod content;
mod decide;
mod drive;
mod effect;
mod handle;
mod id;
mod memory;
mod payload;
mod record;
mod run;
mod scope;
mod store;
mod submission;
#[cfg(test)]
mod tests;
mod transition;

pub use {
    content::{Content, ContentHasher, InvalidDigest, VerifiedReader},
    decide::decide,
    drive::{
        Clock, DriveError, Driven, Driver, FinalAnswer, FoundOut, Guidance, Review, RunHost,
        SavedError, ToolPolicy, history, submit,
    },
    effect::{
        Action, Effect, EffectEvidence, EffectState, EffectStatus, Evidence, Finding, Found,
        Intent, JournalEntry, MAX_ACTION_BYTES, MAX_JOURNAL_BYTES, MAX_JOURNAL_ENTRIES, Replay,
        ToolOutcome, ToolResult,
    },
    handle::{HandleError, ReadSession, Sessions, WriteSession},
    id::{
        ConversationId, EffectId, InvalidId, MAX_ID_BYTES, QueueId, RunId, SessionId, SubmissionId,
        TaskId, WaitKey,
    },
    memory::{MemoryReader, MemoryStore, MemoryWriter, SavePoint},
    moonkit_time::UnixMillis,
    payload::Payload,
    record::{
        Answer, Checkpoint, CheckpointHeader, Continuity, Conversation, ConversationState, Entry,
        EntryHeader, Head, HoldReason, Kept, KeptHeader, KeptKind, Outcome, Receipt, ReceiptState,
        Session, SessionStatus,
    },
    run::{
        Attempt, AttemptFinding, AttemptOutcome, AttemptStatus, Budget, Draining, Failure, Phase,
        PhaseKind, Responded, Response, Resume, Run, Task, TaskState, Terminal, Told, Wait, WaitOn,
        WakeCause,
    },
    scope::{Generation, GenerationExhausted, InvalidScope, ResetGeneration, SessionScope},
    store::{
        Changes, CommitError, Committed, Decision, OpenError, Store, StoreReader, StoreWriter,
        Target, View,
    },
    submission::{Altered, Attachment, Body, Destination, Fingerprint, Submission, SubmissionKind},
    transition::{
        Addition, Admission, Admit, Commit, Ending, Rejection, Reply, Stopped, Transition,
    },
};
