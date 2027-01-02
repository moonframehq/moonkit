//! One run and the steps it goes through.

use {
    super::{
        Addition, ConversationId, Destination, Effect, EffectId, EffectState, Generation, Head,
        Payload, ResetGeneration, RunId, SubmissionId, TaskId, WaitKey,
    },
    moonkit_llm::{CompletionResponse, Usage},
    moonkit_time::UnixMillis,
    serde::{Deserialize, Serialize},
};

/// The work started by one submission. Every step writes this again, so it
/// holds no text, arguments or results. The runner's state is kept apart in a
/// [`Checkpoint`](super::Checkpoint), what calls returned in
/// [`Kept`](super::Kept) records, and the conversation in its log.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Run {
    pub id: RunId,
    pub conversation: ConversationId,
    pub submission: SubmissionId,
    /// The reset generation this run was admitted under, or a person last
    /// chose to continue it under. Under any other it goes no further.
    pub confirmed_under: ResetGeneration,
    /// The head of the conversation this run last read or wrote. If the
    /// conversation's differs, something else changed its history.
    pub head: Head,
    /// Model attempts so far, including those that failed.
    pub attempts: u32,
    /// Every response counted once.
    pub usage: Usage,
    /// Active time of requests whose answer was lost, which the last saved
    /// state does not count. Every state saved after has to, and clears it.
    pub lost_ms: u64,
    pub phase: Phase,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Phase {
    /// The next step is a model attempt from the last checkpoint.
    Ready,
    /// A model request was recorded and may have been sent.
    Requesting(Attempt),
    /// The model answered. Its calls settle one by one, then the run
    /// advances or finishes.
    Responded(Response),
    /// Waiting with no worker needed. It keeps the conversation's slot.
    Parked {
        wait: Wait,
        resume: Resume,
    },
    /// Stop won. Nothing starts any more, and what is running drains.
    Cancelling {
        since: UnixMillis,
        work: Draining,
    },
    Finished {
        terminal: Terminal,
        at: UnixMillis,
    },
}

/// What a stopped run had begun. It is kept to record how it ended, never to
/// go on from.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Draining {
    Nothing,
    /// A model request. Of a late response only the usage is kept.
    Request(Attempt),
    /// A response whose calls may have run, parked or not. Late outcomes are
    /// recorded on them, so history can tell the next run what happened.
    Batch(Response),
}

/// A [`Phase`] without its data.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum PhaseKind {
    Ready,
    Requesting,
    Responded,
    Parked,
    Cancelling,
    Finished,
}

impl Phase {
    #[must_use]
    pub fn kind(&self) -> PhaseKind {
        match self {
            Self::Ready => PhaseKind::Ready,
            Self::Requesting(_) => PhaseKind::Requesting,
            Self::Responded(_) => PhaseKind::Responded,
            Self::Parked { .. } => PhaseKind::Parked,
            Self::Cancelling { .. } => PhaseKind::Cancelling,
            Self::Finished { .. } => PhaseKind::Finished,
        }
    }
}

/// How a run ended, without its answer.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum Terminal {
    Completed,
    Failed(Failure),
    Cancelled,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[non_exhaustive]
pub enum Failure {
    /// Its time ran out.
    Deadline,
    /// A fault of our own.
    Internal,
    /// It used up its steps, retries or tokens.
    Limit,
    /// The provider refused or kept failing.
    Provider,
}

/// What one model request may use.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Budget {
    pub output_tokens: Option<u32>,
    /// Active time left, which does not run down while the run is parked.
    pub active_ms: Option<u64>,
}

/// One recorded model request.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Attempt {
    /// From 1, over the whole run.
    pub number: u32,
    pub destination: Destination,
    pub budget: Budget,
    pub began: UnixMillis,
    pub status: AttemptStatus,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum AttemptStatus {
    /// Sent by `writer`. To any other writer it was interrupted, and the
    /// provider may have billed it.
    InFlight {
        writer: Generation,
    },
    Uncertain {
        since: UnixMillis,
    },
}

impl Attempt {
    #[must_use]
    pub fn in_flight(&self, writer: Generation) -> bool {
        self.status == AttemptStatus::InFlight { writer }
    }
}

/// How a model request ended, as the worker that sent it saw it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum AttemptOutcome {
    Responded(Responded),
    /// Certainly not accepted: never sent, or refused by a rate limit. The
    /// run is ready for another attempt under its usual retry rules, which
    /// `state` counts it against. Without one the last saved state stays.
    NotAccepted {
        state: Option<Payload>,
    },
    /// The provider may have accepted and billed it.
    Uncertain,
}

/// A response, and the runner's state once it took it in.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Responded {
    pub response: Response,
    /// Required when the response calls tools, whose results a new process
    /// must be able to continue from. Without calls it may be a final answer,
    /// which leaves the runner no state.
    pub state: Option<Payload>,
    /// What this step adds to the log. Dropped along with `state` once the
    /// run is stopped.
    pub added: Option<Addition>,
}

/// What a lookup or a person found out about an uncertain request.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum AttemptFinding {
    /// The provider still had the response.
    Retrieved(Responded),
    /// The response is lost, or there was none. A person accepted that
    /// asking again may be billed twice.
    AskAgain,
}

/// What a run has to know about a complete model response: the state of its
/// tool calls, in the order the model made them. Text, reasoning and arguments
/// are in the runner's state.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Response {
    pub usage: Usage,
    pub(super) tasks: Vec<Task>,
}

impl Response {
    /// Gives each call of `completion` an id from `mint`.
    pub fn new(completion: &CompletionResponse, mut mint: impl FnMut() -> TaskId) -> Self {
        let tasks = completion.tool_calls.iter().map(|call| Task {
            id: mint(),
            call: call.id.clone(),
            tool: call.name.clone(),
            state: TaskState::Pending,
        });
        Self {
            usage: completion.usage.clone(),
            tasks: tasks.collect(),
        }
    }

    #[must_use]
    pub fn tasks(&self) -> &[Task] {
        &self.tasks
    }

    /// Whether every call has a certain outcome, so the batch can be paired
    /// with its results and the run can go on.
    #[must_use]
    pub fn is_settled(&self) -> bool {
        self.tasks.iter().all(|task| task.state.is_settled())
    }
}

/// One tool call of a response.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Task {
    pub id: TaskId,
    /// The model's id of the call.
    pub call: String,
    pub tool: String,
    pub state: TaskState,
}

impl Task {
    /// How to pair this call in the history of a run that ends now. `open`
    /// are the open effects loaded with the run.
    ///
    /// The state alone is not enough. A reset can lose an intent that the
    /// action journal kept, and the call then looks as if it never ran.
    #[must_use]
    pub fn told(&self, open: &[Effect]) -> Told {
        match &self.state {
            TaskState::Ran => Told::Result,
            TaskState::Open { .. } => Told::Unknown,
            TaskState::Pending | TaskState::NotRun if self.open_effect(open).is_some() => {
                Told::Unknown
            },
            TaskState::NotRun => Told::Result,
            TaskState::Pending => Told::NotRun,
        }
    }

    pub(super) fn open_effect<'a>(&self, open: &'a [Effect]) -> Option<&'a Effect> {
        open.iter().find(|e| e.task == self.id && e.is_open())
    }
}

/// What became of a call. What it returned is in its
/// [`Kept`](super::Kept) record.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum TaskState {
    Pending,
    /// Dispatched with no certain outcome yet.
    Open {
        effect: EffectId,
    },
    /// Settled without running: refused, invalid or certainly not sent. It
    /// may still be attempted again.
    NotRun,
    /// Ran to its end. So did a replayable read that its host gave up on,
    /// such as after a timeout.
    Ran,
}

impl TaskState {
    /// A missing outcome after an intent is uncertain.
    #[must_use]
    pub fn effect(&self) -> EffectState {
        match self {
            Self::Pending | Self::NotRun => EffectState::NotDispatched,
            Self::Open { .. } => EffectState::Uncertain,
            Self::Ran => EffectState::Completed,
        }
    }

    #[must_use]
    pub fn is_settled(&self) -> bool {
        match self {
            Self::Pending | Self::Open { .. } => false,
            Self::NotRun | Self::Ran => true,
        }
    }
}

/// What the model is told about a call when its run ends. Providers want
/// exactly one result for every call, so each state has an answer.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Told {
    /// The call has a certain outcome, which its [`Kept`](super::Kept) record
    /// holds.
    Result,
    /// It was never dispatched.
    NotRun,
    /// It may have run. Whatever its host reported, such as a timeout, would
    /// read as a failure, so the model is not given that.
    Unknown,
}

impl Told {
    /// The text of the result to write, unless the call has its own. Neither
    /// claims that an uncertain action succeeded or failed.
    #[must_use]
    pub fn notice(self) -> Option<&'static str> {
        match self {
            Self::Result => None,
            Self::NotRun => Some("This call did not run."),
            Self::Unknown => Some(
                "This call was interrupted. It may or may not have taken effect. \
                 Check the current state before relying on it or repeating it.",
            ),
        }
    }
}

/// What a parked run waits for, and until when by the wall clock.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Wait {
    pub on: WaitOn,
    pub expires_at: Option<UnixMillis>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum WaitOn {
    /// A person's answer about this call.
    Approval(TaskId),
    Child(RunId),
    Signal(WaitKey),
}

/// Where a parked run picks up.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Resume {
    Ready,
    Responded(Response),
}

/// What ended a wait.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum WakeCause {
    /// What the run was waiting for happened.
    Arrived(WaitOn),
    /// The wait's deadline passed.
    Expired,
}
