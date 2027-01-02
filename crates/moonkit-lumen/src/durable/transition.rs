//! Every change a session can go through, what each answers, and why one is
//! refused.

use {
    super::{
        AttemptFinding, AttemptOutcome, Budget, Content, ConversationId, Destination, EffectId,
        Evidence, Failure, Finding, Generation, Head, HoldReason, Intent, Outcome, Payload,
        PhaseKind, QueueId, RunId, Submission, SubmissionId, Target, TaskId, Terminal, ToolOutcome,
        ToolResult, Wait, WakeCause,
    },
    moonkit_time::UnixMillis,
};

/// A transition, and the writer it was prepared by.
///
/// Take `writer` from the handle when the work starts, and from the
/// challenge for an approval's answer. One that waited in a queue while the
/// session went to another writer is then refused.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Commit {
    pub writer: Generation,
    pub at: UnixMillis,
    pub transition: Transition,
}

/// One whole step. Those with a `head` name the history the caller built on,
/// and are refused if the conversation has moved.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Transition {
    CreateConversation {
        conversation: ConversationId,
    },
    /// Removes a conversation with no active run. Its id is never reused.
    DeleteConversation {
        conversation: ConversationId,
    },
    /// Accepts a submission once and takes the conversation's slot.
    Admit(Box<Admit>),
    /// Records a model request before it is sent.
    BeginAttempt {
        run: RunId,
        head: Head,
        destination: Destination,
        budget: Budget,
    },
    /// Records how the request this writer sent ended.
    RecordAttempt {
        run: RunId,
        attempt: u32,
        outcome: AttemptOutcome,
    },
    /// Settles a request that may have been billed.
    ResolveAttempt {
        run: RunId,
        attempt: u32,
        finding: AttemptFinding,
    },
    /// Records a tool call before it runs. Dispatch only after this commits.
    IntendTool {
        run: RunId,
        task: TaskId,
        intent: Intent,
    },
    /// Records how the call this writer dispatched ended, its result and its
    /// effect together.
    RecordTool {
        run: RunId,
        effect: EffectId,
        outcome: ToolOutcome,
    },
    /// Lets a read that this writer dispatched run again, because its worker
    /// was dropped before it ended. One left by another writer needs no such
    /// step: [`Self::IntendTool`] then replaces it.
    DropRead {
        run: RunId,
        effect: EffectId,
    },
    /// Settles a call that never ran: denied, invalid or unknown.
    RefuseTool {
        run: RunId,
        task: TaskId,
        result: ToolResult,
    },
    /// Settles one uncertain effect, whatever became of its run. There is no
    /// way to settle several at once.
    ResolveEffect {
        run: RunId,
        effect: EffectId,
        finding: Finding,
        by: Evidence,
    },
    /// Takes the run past a settled batch, with the next state and everything
    /// the batch adds to the log, which it needs if the batch has calls.
    Advance {
        run: RunId,
        head: Head,
        /// Absent if the response was recorded with the state to go on from.
        state: Option<Payload>,
        added: Option<Addition>,
    },
    /// Waits without a worker, keeping the slot.
    Park {
        run: RunId,
        head: Head,
        wait: Wait,
        /// The runner's state at the moment it stopped.
        state: Payload,
    },
    /// Claims the continuation of a parked run. `state` tells the runner why
    /// it woke.
    Wake {
        run: RunId,
        head: Head,
        cause: WakeCause,
        state: Payload,
    },
    /// A person chose to continue this run after a reset, knowing that its
    /// next step may have been taken already. Counts until the next reset.
    /// It settles no uncertain request or effect.
    ConfirmRun {
        run: RunId,
    },
    Stop {
        run: RunId,
    },
    Finish {
        run: RunId,
        ending: Ending,
    },
    /// Removes an answer and keeps its receipt.
    DeleteAnswer {
        conversation: ConversationId,
        submission: SubmissionId,
    },
    /// Stops all new work until a person has reviewed the session.
    Hold {
        reason: HoldReason,
    },
    /// A person reviewed the session. Uncertain effects keep blocking, and
    /// after a reset each run that was active needs its own
    /// [`Self::ConfirmRun`].
    Release,
}

/// `state` is the runner's state before its first step.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Admit {
    pub submission: Submission,
    pub run: RunId,
    pub state: Payload,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Ending {
    Completed {
        answer: Payload,
        /// When the answer expires, or never.
        until: Option<UnixMillis>,
        /// Absent if the last response was recorded with it, which then has
        /// no calls.
        added: Option<Addition>,
    },
    /// Needs an addition if the run has an unfinished batch, whether or not
    /// any of its calls ran: the log already has what led to it.
    Failed {
        failure: Failure,
        added: Option<Addition>,
    },
    /// Ends a stopped run once everything it had running has drained. Needs
    /// an addition like `Failed`.
    Cancelled { added: Option<Addition> },
    /// Ends a run whose batch cannot be closed, because what was saved about
    /// it cannot be read. Cancelled if Stop came first, otherwise failed by
    /// `failure`.
    ///
    /// The log then keeps what led to the batch and nothing of the batch, so
    /// no later run knows that its calls may have run. The session is held
    /// with [`HoldReason::Records`] until a person has looked.
    Unreadable { failure: Failure },
}

/// What one step adds to its conversation's log, in the same commit as the
/// state that counts on it.
///
/// To end a run, pair every call of an unfinished batch through
/// [`Task::told`](super::Task::told).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Addition {
    /// The log it was built on.
    pub head: Head,
    /// In order, one [`Entry`](super::Entry) each.
    pub entries: Vec<Payload>,
    /// For [`ConversationState::Live`](super::ConversationState::Live), to
    /// read the log up to here.
    pub log: Payload,
    pub steering: Vec<QueueId>,
}

impl Transition {
    /// The records a store must load to decide this.
    #[must_use]
    pub fn target(&self) -> Target {
        match self {
            Self::CreateConversation { conversation }
            | Self::DeleteConversation { conversation } => {
                Target::Conversation(conversation.clone())
            },
            Self::Admit(admit) => Target::Submission {
                conversation: admit.submission.conversation().clone(),
                submission: admit.submission.id().clone(),
                run: Some(admit.run.clone()),
                contents: admit.submission.contents().collect(),
            },
            Self::DeleteAnswer {
                conversation,
                submission,
            } => Target::Submission {
                conversation: conversation.clone(),
                submission: submission.clone(),
                run: None,
                contents: Vec::new(),
            },
            Self::BeginAttempt { run, .. }
            | Self::RecordAttempt { run, .. }
            | Self::ResolveAttempt { run, .. }
            | Self::IntendTool { run, .. }
            | Self::RecordTool { run, .. }
            | Self::RefuseTool { run, .. }
            | Self::Advance { run, .. }
            | Self::Park { run, .. }
            | Self::Wake { run, .. }
            | Self::ConfirmRun { run }
            | Self::Stop { run }
            | Self::Finish { run, .. } => Target::Run(run.clone()),
            Self::DropRead { run, effect } | Self::ResolveEffect { run, effect, .. } => {
                Target::Effect {
                    run: run.clone(),
                    effect: effect.clone(),
                }
            },
            Self::Hold { .. } | Self::Release => Target::Session,
        }
    }
}

/// What a committed transition answers.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Reply {
    Done,
    Admission(Admission),
    /// The number of the request to send.
    Attempt(u32),
    /// The conversation's new head.
    Advanced(Head),
    Stop(Stopped),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Admission {
    Admitted {
        run: RunId,
    },
    /// Accepted before, and still active.
    Running {
        run: RunId,
    },
    /// Accepted before, and over.
    Settled {
        run: RunId,
        outcome: Outcome,
    },
    /// Completed before, and its answer is gone. Nothing runs again.
    AnswerExpired {
        run: RunId,
    },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Stopped {
    /// Stop won. Drain what is running, then finish as cancelled.
    Cancelling,
    /// The run was already over.
    Finished(Terminal),
}

/// Why a transition was refused. Nothing was written.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
#[non_exhaustive]
pub enum Rejection {
    // keep-sorted start block=yes
    #[error("Model request {attempt} is still running")]
    AttemptInFlight { attempt: u32 },
    #[error("Model request {attempt} may have been billed and needs review")]
    AttemptUncertain { attempt: u32 },
    #[error("The run is being cancelled")]
    Cancelling,
    #[error("Some attachments are not stored yet")]
    ContentMissing { contents: Vec<Content> },
    #[error("The conversation was deleted")]
    ConversationDeleted,
    #[error("The conversation already exists")]
    ConversationExists,
    #[error("Another run holds the conversation")]
    ConversationBusy { active: RunId },
    #[error("Two calls share the id {task}")]
    DuplicateTask { task: TaskId },
    #[error("An effect already has the id {effect}")]
    EffectExists { effect: EffectId },
    #[error("The action is still running")]
    EffectInFlight { effect: EffectId },
    #[error("The action may have run and needs review")]
    EffectUncertain { effect: EffectId },
    #[error("Earlier actions may have run and need review first")]
    EffectsUnresolved { effects: Vec<EffectId> },
    #[error("The submission id was used for different content")]
    FingerprintMismatch { run: RunId },
    #[error("The conversation moved from {expected:?} to {actual:?}")]
    HeadChanged { expected: Head, actual: Head },
    #[error("The history would not mention some calls")]
    HistoryMissing { tasks: Vec<TaskId> },
    #[error("The session needs review")]
    Held { reason: HoldReason },
    #[error("The wait has not expired")]
    NotExpired { expires_at: Option<UnixMillis> },
    #[error("This submission predates a reset and has no receipt")]
    ReceiptUnknown,
    #[error("The stored records of the run disagree")]
    RecordsDisagree,
    #[error("The run id is already used")]
    RunExists,
    #[error("The run is over")]
    RunFinished { terminal: Terminal },
    #[error("A person has to choose whether to continue this run after a reset")]
    RunUnconfirmed { run: RunId },
    #[error("The session went to another writer")]
    StaleWriter { current: Generation },
    #[error("A response with tool calls needs the runner's state")]
    StateMissing,
    #[error("The tool call already ran")]
    TaskRan { task: TaskId },
    #[error("Some tool calls are not settled")]
    TasksUnsettled,
    #[error("There is no such request")]
    UnknownAttempt { attempt: u32 },
    #[error("There is no such conversation")]
    UnknownConversation,
    #[error("There is no such unresolved action")]
    UnknownEffect { effect: EffectId },
    #[error("There is no such run")]
    UnknownRun,
    #[error("There is no such submission")]
    UnknownSubmission,
    #[error("There is no such tool call")]
    UnknownTask { task: TaskId },
    #[error("The wait expired")]
    WaitExpired { at: UnixMillis },
    #[error("The run is not waiting for that")]
    WrongCause,
    #[error("The run is {found:?}, which does not allow this")]
    WrongPhase { found: PhaseKind },
    // keep-sorted end
}
