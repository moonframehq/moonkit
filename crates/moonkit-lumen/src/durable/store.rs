//! What a database implements. The traits block; drivers use the async
//! handles in `handle.rs`, which keep them off the runtime's threads.

use {
    super::{
        Checkpoint, Commit, Content, Conversation, ConversationId, Effect, EffectEvidence,
        EffectId, Entry, Head, Kept, Payload, Receipt, Rejection, Reply, Run, RunId, Session,
        SessionScope, Submission, SubmissionId,
    },
    moonkit_time::UnixMillis,
    std::io::{Read, Write},
};

/// Opens sessions.
///
/// Every implementation promises:
///
/// - A session has at most one writer at a time, across processes. Opening
///   another fails with [`OpenError::Busy`] and never waits.
/// - [`Self::open`] and [`Self::create`] commit the writer's own generation
///   before returning: [`Session::created`] for a new session, otherwise
///   [`Session::reopened`]. A reset generation is also synced.
/// - A marker outside the database tells whether commits may be missing. When
///   they may be, `open` passes
///   [`Continuity::MayHaveLostCommits`](super::Continuity) with the marker's
///   generation, and in that same commit puts back every journaled action
///   without an effect record through
///   [`JournalEntry::into_uncertain`](super::JournalEntry::into_uncertain).
/// - When the database is gone but its marker remains, the session still
///   exists. `open` starts it over with [`Session::rebuilt`], held, `create`
///   fails with [`OpenError::Exists`] and `view` with [`OpenError::Lost`].
/// - [`Self::view`] takes no lock, writes nothing and never waits for a
///   writer. Until a writer has recorded a loss, it reports the session
///   through [`Session::viewed`].
/// - Stored content is removed only by `open`, before it returns, and only if
///   no stored submission names it and the session it returns is not held. So
///   what a writer kept is there for the whole time that writer has to admit
///   it, and lost records take no attachment with them before a person has
///   looked. What a hold left behind goes at the next open that is not held.
///   Staged content that was never kept may go at any open.
pub trait Store: Send + Sync + 'static {
    type Error: std::error::Error + Send + Sync + 'static;
    type Reader: StoreReader<Error = Self::Error>;
    type Writer: StoreWriter<Error = Self::Error>;

    /// Starts a session that does not exist yet.
    fn create(&self, scope: &SessionScope) -> Result<Self::Writer, OpenError<Self::Error>>;

    /// Takes over an existing session. Never creates one.
    fn open(
        &self,
        scope: &SessionScope,
        at: UnixMillis,
    ) -> Result<Self::Writer, OpenError<Self::Error>>;

    /// Looks at a session without owning it.
    fn view(
        &self,
        scope: &SessionScope,
        at: UnixMillis,
    ) -> Result<Self::Reader, OpenError<Self::Error>>;
}

/// Reads committed state. Each call sees one consistent commit.
pub trait StoreReader: Send + 'static {
    type Error: std::error::Error + Send + Sync + 'static;

    /// The records `target` names. See [`View`] for what each field holds.
    fn load(&self, target: &Target) -> Result<View, Self::Error>;

    /// Every conversation, deleted ones included, in any order. Those with an
    /// active run are what recovery looks at.
    fn conversations(&self) -> Result<Vec<Conversation>, Self::Error>;

    /// The last checkpoint of a run.
    fn checkpoint(&self, run: &RunId) -> Result<Option<Checkpoint>, Self::Error>;

    /// What is kept about the calls of a run's batch, in any order.
    fn kept(&self, run: &RunId) -> Result<Vec<Kept>, Self::Error>;

    /// The evidence of an [open](Effect::is_open) effect. `None` if there is
    /// no such effect, or if a reset left only its journal entry.
    fn evidence(&self, effect: &EffectId) -> Result<Option<Payload>, Self::Error>;

    /// A submission as it was frozen.
    fn submission(
        &self,
        conversation: &ConversationId,
        submission: &SubmissionId,
    ) -> Result<Option<Submission>, Self::Error>;

    /// Up to `limit` entries of the log added after `after`, oldest first and
    /// without a gap.
    fn entries(
        &self,
        conversation: &ConversationId,
        after: Head,
        limit: usize,
    ) -> Result<Vec<Entry>, Self::Error>;

    /// Opens stored bytes, read through a
    /// [`VerifiedReader`](super::VerifiedReader). `None` if they are not
    /// stored, which after a hard reset can happen to an admitted submission:
    /// check before resuming it.
    fn content(&self, content: Content) -> Result<Option<Box<dyn Read + Send>>, Self::Error>;
}

/// The one writer of a session, which holds its lock until dropped.
pub trait StoreWriter: StoreReader {
    /// Where new content is written. It needs nothing from the writer while
    /// it is filled, so a large attachment never holds up a commit. Dropping
    /// it discards the bytes.
    type Staged: Write + Send + 'static;

    /// Starts taking in content. A failure here or in [`Self::keep`] leaves
    /// the writer usable.
    fn stage(&mut self) -> Result<Self::Staged, Self::Error>;

    /// Stores everything written to `staged` and says what it is, digested
    /// from the bytes as they were written. Storing the same content again
    /// changes nothing. It is synced no later than [`Self::close`].
    fn keep(&mut self, staged: Self::Staged) -> Result<Content, Self::Error>;

    /// Commits one whole transition.
    ///
    /// In a single write transaction, load [`Commit::transition`]'s
    /// [`target`](super::Transition::target), pass it to
    /// [`decide`](super::decide) and write every record of the [`Changes`].
    /// `decide` checks the writer generation against the session record read
    /// in that transaction, so never pass a cached one.
    ///
    /// - A rejection, or a decision without changes, writes nothing.
    /// - The changes are written whole or not at all, and a reset that loses
    ///   one of them loses all. So no checkpoint counts on entries that are
    ///   not there, and none are there that it does not know of.
    /// - When an effect in the changes
    ///   [needs a journal entry](super::Effect::needs_journal), that entry is
    ///   synced before this returns. It is removed only after the record that
    ///   settled the effect has been synced.
    /// - A journal holds [`MAX_JOURNAL_ENTRIES`](super::MAX_JOURNAL_ENTRIES)
    ///   and [`MAX_JOURNAL_BYTES`](super::MAX_JOURNAL_BYTES) of open effects.
    ///   Settled ones never count: sync to make room for a new one. Past
    ///   either limit fail with [`CommitError::JournalFull`], having written
    ///   nothing.
    /// - [`CommitError::Storage`] means the outcome is unknown. The writer
    ///   must then be dropped, and the session reopened to see what was
    ///   committed.
    fn commit(&mut self, commit: Commit) -> Result<Committed, CommitError<Self::Error>>;

    /// Orderly exit: syncs everything, kept content included, so the next open knows nothing was
    /// lost. Dropping a writer instead leaves the session as a crash would.
    fn close(self) -> Result<(), Self::Error>
    where
        Self: Sized;
}

/// The records one decision or one look needs.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Target {
    Session,
    Conversation(ConversationId),
    Submission {
        conversation: ConversationId,
        submission: SubmissionId,
        /// A run to load as well, to see whether its id is taken.
        run: Option<RunId>,
        /// Content to look for.
        contents: Vec<Content>,
    },
    /// A run with its own conversation and receipt.
    Run(RunId),
    /// The same, and the evidence of one effect.
    Effect {
        run: RunId,
        effect: EffectId,
    },
}

/// Saved records from one consistent read. A record that does not exist, or
/// that the [`Target`] does not name, is absent.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct View {
    pub session: Session,
    pub conversation: Option<Conversation>,
    pub receipt: Option<Receipt>,
    pub run: Option<Run>,
    /// Every [open](Effect::is_open) effect of the session, whatever the
    /// target, in any order.
    pub effects: Vec<Effect>,
    /// Of the target's effect, if that is open and no reset lost it.
    pub evidence: Option<Payload>,
    /// Those of the target's contents that are not stored.
    pub missing: Vec<Content>,
}

/// What [`decide`](super::decide) settled on.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Decision {
    pub reply: Reply,
    /// Absent when there is nothing to write, as for a repeated submission.
    pub changes: Option<Box<Changes>>,
}

/// Records to write in one transaction, each replacing the one with its key.
/// An absent one stays as it is. Apply `purge` first, then `forget`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Changes {
    /// Delete this conversation's entries, runs, checkpoints, receipts and
    /// submissions, and what is kept of its runs' calls. Its effects stay.
    pub purge: Option<ConversationId>,
    /// Delete everything kept about the calls of this run.
    pub forget: Option<RunId>,
    pub session: Session,
    /// Keyed by id.
    pub conversation: Option<Conversation>,
    /// Keyed by conversation and id.
    pub submission: Option<Submission>,
    /// Keyed by conversation and submission.
    pub receipt: Option<Receipt>,
    /// Keyed by id.
    pub run: Option<Run>,
    /// Keyed by run.
    pub checkpoint: Option<Checkpoint>,
    /// Keyed by run and task.
    pub kept: Vec<Kept>,
    /// Keyed by conversation and head. Always new, and right after the last
    /// one of the conversation.
    pub entries: Vec<Entry>,
    /// Keyed by id. Settled ones may be removed once their journal entry is.
    /// Delete the evidence of each that is no longer open.
    pub effects: Vec<Effect>,
    /// Of one in `effects`, keyed by its id.
    pub evidence: Option<EffectEvidence>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Committed {
    /// [`Session::commits`] after this, unchanged if nothing was written.
    pub sequence: u64,
    pub reply: Reply,
}

#[derive(Debug, thiserror::Error)]
pub enum CommitError<E> {
    /// Nothing was written.
    #[error(transparent)]
    Rejected(#[from] Rejection),
    /// Too many actions wait for an outcome or a review. Nothing was written,
    /// the action must not run, and the writer stays usable.
    #[error("Too many actions are waiting for an outcome or a review")]
    JournalFull,
    /// It may or may not have been written.
    #[error("Could not commit to the session store")]
    Storage(#[source] E),
}

#[derive(Debug, thiserror::Error)]
pub enum OpenError<E> {
    #[error("Another writer has the session")]
    Busy,
    #[error("The session already exists")]
    Exists,
    #[error(transparent)]
    Generations(#[from] super::GenerationExhausted),
    /// Its database is gone. Opening it for writing starts it over, held for
    /// review.
    #[error("The session's records are gone")]
    Lost,
    #[error("There is no such session")]
    Unknown,
    #[error("Could not open the session store")]
    Storage(#[source] E),
}
