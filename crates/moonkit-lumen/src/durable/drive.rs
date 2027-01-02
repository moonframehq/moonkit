//! Runs, resumes and ends one admitted run over any store.
//!
//! [`submit`] admits a prompt. A [`Driver`] then takes its run as far as it
//! can go: [`Driver::drive`] starts it, or continues it from whatever an
//! earlier process saved, and returns once it is over or someone has to
//! answer a [`Review`]. Each kind of review has a call that answers it, after
//! which `drive` goes on. Nothing here answers one by itself.
//!
//! Dropping the future of `drive` is safe at any point and leaves the run as
//! a crash would. To hand the session over, [`WriteSession::abandon`] it.

mod core;
mod host;
mod provider;
mod saved;

pub use saved::{FinalAnswer, SavedError};
use {
    self::{
        core::{Call, Core},
        host::Recording,
        saved::{End, Step},
    },
    crate::durable::{
        Action, Addition, Admission, Admit, Attempt, AttemptFinding, AttemptOutcome, Commit,
        ConversationId, ConversationState, Destination, Draining, Effect, EffectId, Ending, Entry,
        Evidence, Failure, Finding, HandleError, Head, HoldReason, Kept, KeptKind, Outcome,
        Payload, Phase, QueueId, ReceiptState, Rejection, Replay, Reply, Response, Resume, Run,
        RunId, SessionStatus, Stopped, StoreWriter, Submission, Target, TaskId, TaskState, Told,
        ToolResult, Transition, UnixMillis, View, Wait, WriteSession,
    },
    async_trait::async_trait,
    moonkit_harness::{
        AgentRunResult, Host, Past, RunState, ToolAudience, ToolCatalog, ToolIntent, ToolOutcome,
        Transcript, Turn, resume, resume_lazy, run_after, run_lazy_after,
    },
    moonkit_llm::{ChatMessage, LlmProvider, ToolCall},
    std::{collections::HashMap, sync::Arc, time::Duration},
};

/// Tells the time of each commit.
pub type Clock = Arc<dyn Fn() -> UnixMillis + Send + Sync>;

type Result<T, E> = std::result::Result<T, DriveError<E>>;

/// The run stays where its last commit left it, unless this says otherwise.
#[derive(Debug, thiserror::Error)]
pub enum DriveError<E> {
    /// After anything but a rejection or a full journal the session is
    /// closed. Open it again and drive the run from there.
    #[error(transparent)]
    Session(#[from] HandleError<E>),
    /// What was saved cannot be read, perhaps because another version wrote
    /// it. The run goes no further here, but [`Driver::stop`] and another
    /// `drive` still end it.
    #[error(transparent)]
    Saved(#[from] SavedError),
    /// The runner could not take the saved run up again. Nothing was sent or
    /// run. Correct what [`RunHost::turn`] or [`RunHost::account`] supplies,
    /// if it says so, and drive the run again, or stop it.
    #[error(transparent)]
    Runner(moonkit_harness::Error),
    /// Another call is driving this run, perhaps through another [`Driver`].
    #[error("The run is already being driven")]
    Driving,
}

impl<E> From<Rejection> for DriveError<E> {
    fn from(rejection: Rejection) -> Self {
        Self::Session(rejection.into())
    }
}

impl<E> DriveError<E> {
    fn rejection(&self) -> Option<&Rejection> {
        match self {
            Self::Session(HandleError::Rejected(rejection)) => Some(rejection),
            Self::Session(_) | Self::Saved(_) | Self::Runner(_) | Self::Driving => None,
        }
    }

    /// Whether the session can still be read and written.
    fn is_open(&self) -> bool {
        match self {
            Self::Session(error) => {
                matches!(error, HandleError::Rejected(_) | HandleError::JournalFull)
            },
            Self::Saved(_) | Self::Runner(_) | Self::Driving => true,
        }
    }
}

/// What a tool call is, by the policy of this moment.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ToolPolicy {
    pub action: Action,
    pub replay: Replay,
}

/// Queued guidance for a run that is under way.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Guidance {
    pub id: QueueId,
    pub text: String,
}

/// The application's side of a durable run.
///
/// The driver adds its own part to some methods of [`Host`]:
/// [`Host::cancelled`] stops the run for good, so drop the future of
/// [`Driver::drive`] instead to continue later. [`Host::steer`],
/// [`Host::run_recorder`] and [`Host::memory_writer`] are not asked.
#[async_trait]
pub trait RunHost: Host {
    /// The turn as this process would start it: providers, tools, controls
    /// and limits, with only the run's own prompt as messages. The driver
    /// continues the saved conversation with it, or drops the prompt if the
    /// run already has it. The first limits stay with the run.
    ///
    /// The saved conversation includes whatever [`Host::before_agent_start`]
    /// put there, so replace a system message instead of adding another.
    fn turn(&self) -> Turn;

    /// Set for a run with lazy tools, the same way each time.
    fn catalog(&self) -> Option<(&ToolCatalog, ToolAudience)> {
        None
    }

    /// Asked with the arguments the tool will receive.
    fn policy(&self, call: &ToolCall) -> ToolPolicy;

    /// Names the account behind a provider that this host returned, here or
    /// from one of its other methods. Two accounts can share a name, model
    /// and history scope, so compare with [`Arc::ptr_eq`] if that is all the
    /// provider says.
    ///
    /// The name is saved with the conversation, where it decides who gets
    /// the reasoning and metadata that one provider keeps hidden. It has to
    /// stay the same when a key rotates, and differ for every other account.
    /// Never derive it from a credential, not even as a hash.
    ///
    /// `None` if it is not known. The provider is then nobody seen before:
    /// each run starts without the hidden parts, and a run that already got
    /// a response cannot be resumed, only stopped. Its cooldowns are also
    /// forgotten with each call to [`Driver::drive`].
    fn account(&self, provider: &Arc<dyn LlmProvider>) -> Option<String>;

    /// What a review calls this provider. Never include credentials.
    fn destination(&self, provider: &dyn LlmProvider) -> Destination {
        Destination(format!("{}/{}", provider.name(), provider.id()))
    }

    /// Takes the guidance to add after a batch. Until a history entry names
    /// its id a crash can lose it, so return it again in a later process.
    async fn guidance(&self) -> Vec<Guidance> {
        Vec::new()
    }

    /// When the answer expires, or never.
    fn answer_until(&self) -> Option<UnixMillis> {
        None
    }
}

/// How far a run got.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Driven {
    /// Over, now or already before. Read its answer with
    /// [`FinalAnswer::read`].
    Finished(Outcome),
    /// Waiting for what [`Transition::Park`] named.
    Parked(Wait),
    /// Nothing more happens until every one of these is answered.
    Review(Vec<Review>),
}

/// Something only a person, or proof, can settle.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Review {
    /// Answered by [`Driver::release`], before anything below it. See the
    /// README for what to tell the person first.
    Held {
        reason: HoldReason,
        since: UnixMillis,
    },
    /// A reset may have lost this run's last steps. Answered by
    /// [`Driver::confirm_run`] or [`Driver::stop`].
    Unconfirmed,
    /// A request that may have been billed. Answered by
    /// [`Driver::ask_again`] or [`Driver::stop`].
    Attempt(Attempt),
    /// An action that may have run, of this run or another of the session.
    /// Answered by [`Driver::resolve`]. [`WriteSession::evidence`] has the
    /// call with its arguments, as a private [`ToolIntent`].
    Effect(Box<Effect>),
}

/// What was found out about one action.
#[derive(Clone, Debug, PartialEq)]
pub enum FoundOut {
    /// It happened, and the model is told this.
    Done(ToolOutcome),
    /// It did not. The call is approved and run again.
    NotDone,
}

/// Admits `submission` as `run`, once. Store its attachments first.
///
/// Only [`Admission::Admitted`] and [`Admission::Running`] leave something to
/// drive. The others answer a repeated submission from its receipt.
pub async fn submit<W: StoreWriter>(
    session: &WriteSession<W>,
    submission: Submission,
    run: RunId,
    at: UnixMillis,
) -> Result<Admission, W::Error> {
    let commit = Commit {
        writer: session.generation(),
        at,
        transition: Transition::Admit(Box::new(Admit {
            submission,
            run,
            state: Step::start(),
        })),
    };
    match session.commit(commit).await?.reply {
        Reply::Admission(admission) => Ok(admission),
        Reply::Done | Reply::Attempt(_) | Reply::Advanced(_) | Reply::Stop(_) => {
            Err(Rejection::RecordsDisagree.into())
        },
    }
}

/// The messages of a conversation, as driven runs saved them. They are
/// private like the runner's state. Call
/// [`portable_history`](moonkit_harness::portable_history) before showing
/// them to another provider or account than the one that answered last.
pub async fn history<W: StoreWriter>(
    session: &WriteSession<W>,
    conversation: &ConversationId,
) -> Result<Vec<ChatMessage>, W::Error> {
    let Some((transcript, entries)) = saved_log(session, conversation).await? else {
        return Ok(Vec::new());
    };
    let messages = transcript.history(saved::read_records(&entries)?);
    Ok(messages.map_err(SavedError::from)?)
}

/// The whole log of a conversation and its name. They were saved together, so
/// they still fit after a reset.
async fn saved_log<W: StoreWriter>(
    session: &WriteSession<W>,
    conversation: &ConversationId,
) -> Result<Option<(Transcript, Vec<Entry>)>, W::Error> {
    let target = Target::Conversation(conversation.clone());
    let view = session.load(target).await?;
    let Some(ConversationState::Live {
        head,
        log: Some(log),
        ..
    }) = view.conversation.map(|conversation| conversation.state)
    else {
        return Ok(None);
    };
    let entries = read_log(session, conversation, head).await?;
    Ok(Some((saved::read_log(&log)?, entries)))
}

/// Every entry up to `end`.
async fn read_log<W: StoreWriter>(
    session: &WriteSession<W>,
    conversation: &ConversationId,
    end: Head,
) -> Result<Vec<Entry>, W::Error> {
    const PAGE: usize = 64;
    let mut log = Vec::new();
    let mut after = Head::default();
    while after < end {
        let mut page = session.entries(conversation.clone(), after, PAGE).await?;
        // The log may be longer by now.
        page.retain(|entry| entry.header.head <= end);
        let last = page.last().map(|entry| entry.header.head);
        if last != Some(after.after(page.len())) {
            return Err(Rejection::RecordsDisagree.into());
        }
        after = after.after(page.len());
        log.append(&mut page);
    }
    Ok(log)
}

/// The call with the arguments its tool receives.
fn effective(intent: &ToolIntent<'_>) -> ToolCall {
    ToolCall {
        arguments: intent.arguments().clone(),
        ..intent.call().clone()
    }
}

/// Where the runner takes the run up.
enum Origin {
    /// Before its first response, after the rest of the conversation.
    Past(Box<Past>),
    State(Box<RunState<'static>>),
}

async fn launch(
    turn: Turn,
    catalog: Option<(&ToolCatalog, ToolAudience)>,
    host: &dyn Host,
    from: Origin,
) -> moonkit_harness::Result<AgentRunResult> {
    match (catalog, from) {
        (None, Origin::Past(past)) => run_after(turn, host, *past).await,
        (None, Origin::State(state)) => resume(turn, host, *state).await,
        (Some((catalog, audience)), Origin::Past(past)) => {
            run_lazy_after(turn, host, catalog, audience, *past).await
        },
        (Some((catalog, audience)), Origin::State(state)) => {
            resume_lazy(turn, host, catalog, audience, *state).await
        },
    }
}

/// How a run ends by this error. `None` if it does not: it was stopped, waits
/// for a review, or needs another turn than the one it was given.
fn failure(error: &moonkit_harness::Error) -> Option<Failure> {
    use moonkit_harness::Error;
    if matches!(
        error,
        Error::Cancelled | Error::InvalidTools(_) | Error::State(_) | Error::Uncertain { .. }
    ) {
        return None;
    }
    if matches!(error, Error::Timeout) {
        return Some(Failure::Deadline);
    }
    if matches!(error, Error::IterationLimit(_)) {
        return Some(Failure::Limit);
    }
    if matches!(
        error,
        Error::Interrupted(_) | Error::Provider(_) | Error::VisionUnsupported
    ) {
        return Some(Failure::Provider);
    }
    Some(Failure::Internal)
}

/// `None` if it failed because saved records are missing, damaged or disagree,
/// which trying again does not change.
fn readable<T, E>(read: Result<T, E>) -> Result<Option<T>, E> {
    match read {
        Ok(value) => Ok(Some(value)),
        Err(DriveError::Saved(_)) => Ok(None),
        Err(error) if matches!(error.rejection(), Some(Rejection::RecordsDisagree)) => Ok(None),
        Err(error) => Err(error),
    }
}

/// The batch a run ends with, if it has one.
fn last_batch(phase: &Phase) -> Option<&Response> {
    match phase {
        Phase::Responded(response)
        | Phase::Parked {
            resume: Resume::Responded(response),
            ..
        }
        | Phase::Cancelling {
            work: Draining::Batch(response),
            ..
        } => Some(response),
        Phase::Ready
        | Phase::Requesting(_)
        | Phase::Parked {
            resume: Resume::Ready,
            ..
        }
        | Phase::Cancelling {
            work: Draining::Nothing | Draining::Request(_),
            ..
        }
        | Phase::Finished { .. } => None,
    }
}

/// Takes one admitted run to its end. However many a session has for one run,
/// only one of them drives it at a time.
pub struct Driver<W: StoreWriter> {
    core: Arc<Core<W>>,
}

impl<W: StoreWriter> Driver<W> {
    pub fn new(session: Arc<WriteSession<W>>, run: RunId, clock: Clock) -> Self {
        Self {
            core: Arc::new(Core::new(session, run, clock)),
        }
    }

    /// Takes the run as far as it goes without an answer from anyone.
    ///
    /// Work that is already recorded does not happen again: a saved response
    /// is not requested, and a settled call keeps its result. Only calls
    /// that never ran, and interrupted ones that the policy of then and of
    /// now both let repeat, are run.
    pub async fn drive(&self, host: &dyn RunHost) -> Result<Driven, W::Error> {
        let claim = self.core.session.claim(&self.core.run);
        let _alone = claim.ok_or(DriveError::Driving)?;
        self.core.reset();
        // Left by a call to this that was dropped.
        self.drop_reads(host).await?;
        self.end_dropped_work(None).await?;
        match self.proceed(host).await {
            Err(error) => self.explain(host, error).await,
            driven => driven,
        }
    }

    /// Stops the run. Nothing new starts once this returns. What was running
    /// drains in the current call to [`Self::drive`], or in the next one,
    /// which also finishes the run. Call it on the driver that drives the run:
    /// another one cannot drop the request in flight.
    pub async fn stop(&self) -> Result<Stopped, W::Error> {
        let run = self.core.run.clone();
        let reply = self.core.commit(Transition::Stop { run }).await?;
        let Reply::Stop(stopped) = reply else {
            return Err(Rejection::RecordsDisagree.into());
        };
        if stopped == Stopped::Cancelling {
            self.core.signal.send_modify(|signal| signal.stopped = true);
        }
        Ok(stopped)
    }

    /// Everything that has to be answered before this run can go on.
    pub async fn review(&self, host: &dyn RunHost) -> Result<Vec<Review>, W::Error> {
        let (view, run) = self.load().await?;
        self.reviews(host, &view, &run).await
    }

    /// A person reviewed the session. Runs that were active before a reset
    /// still wait for [`Self::confirm_run`].
    pub async fn release(&self) -> Result<(), W::Error> {
        self.answer(Transition::Release).await
    }

    /// A person chose to continue this run after a reset.
    pub async fn confirm_run(&self) -> Result<(), W::Error> {
        let run = self.core.run.clone();
        self.answer(Transition::ConfirmRun { run }).await
    }

    /// A person accepted that asking the model again may be billed twice.
    pub async fn ask_again(&self, attempt: u32) -> Result<(), W::Error> {
        let finding = AttemptFinding::AskAgain;
        self.answer(Transition::ResolveAttempt {
            run: self.core.run.clone(),
            attempt,
            finding,
        })
        .await
    }

    /// Settles one uncertain action, of this run or of another.
    pub async fn resolve(
        &self,
        effect: &Effect,
        found: FoundOut,
        by: Evidence,
    ) -> Result<(), W::Error> {
        let finding = match found {
            FoundOut::NotDone => Finding::NotDone,
            FoundOut::Done(outcome) => {
                let intent = readable(self.intent(&effect.id).await)?.flatten();
                let result = match intent {
                    Some(intent) => saved::result(&intent.interrupted().resolved(outcome))?,
                    None => self.lost_result(effect, outcome).await?,
                };
                Finding::Done { result }
            },
        };
        self.answer(Transition::ResolveEffect {
            run: effect.run.clone(),
            effect: effect.id.clone(),
            finding,
            by,
        })
        .await
    }

    async fn answer(&self, transition: Transition) -> Result<(), W::Error> {
        self.core.commit(transition).await.map(drop)
    }

    /// The result of an action whose intent is lost or unreadable, for the run
    /// that made the call if it still waits for one.
    async fn lost_result(
        &self,
        effect: &Effect,
        outcome: ToolOutcome,
    ) -> Result<ToolResult, W::Error> {
        let target = Target::Run(effect.run.clone());
        let view = self.core.session.load(target).await?;
        let batch = view.run.as_ref().and_then(|run| last_batch(&run.phase));
        let tasks = batch.map(Response::tasks).unwrap_or_default();
        let Some(task) = tasks.iter().find(|task| task.id == effect.task) else {
            return Ok(saved::unread_result());
        };
        let Some(conversation) = view.conversation else {
            return Err(Rejection::RecordsDisagree.into());
        };
        let (step, head) = self.checkpoint(&effect.run).await?;
        let state = self.state(step, &conversation.id, head).await?;
        let found = state.found(&task.call, outcome);
        Ok(saved::result(&found.map_err(SavedError::from)?)?)
    }

    async fn load(&self) -> Result<(View, Run), W::Error> {
        let target = Target::Run(self.core.run.clone());
        let mut view = self.core.session.load(target).await?;
        let run = view.run.take().ok_or(Rejection::UnknownRun)?;
        Ok((view, run))
    }

    /// The last step of `run`, and the head it was saved at.
    async fn checkpoint(&self, run: &RunId) -> Result<(Step, Head), W::Error> {
        let checkpoint = self.core.session.checkpoint(run.clone()).await?;
        let checkpoint = checkpoint.ok_or(Rejection::RecordsDisagree)?;
        Ok((Step::read(&checkpoint.state)?, checkpoint.header.head))
    }

    /// Puts a step of the runner together with the log it was saved with.
    async fn state(
        &self,
        step: Step,
        conversation: &ConversationId,
        head: Head,
    ) -> Result<RunState<'static>, W::Error> {
        let Step::Runner(step) = step else {
            return Err(Rejection::RecordsDisagree.into());
        };
        let log = read_log(&self.core.session, conversation, head).await?;
        let state = RunState::from_step(&step, saved::read_records(&log)?);
        Ok(state.map_err(SavedError::from)?)
    }

    /// What is kept about the calls of `run`.
    async fn kept(&self, run: &RunId) -> Result<HashMap<TaskId, Kept>, W::Error> {
        let kept = self.core.session.kept(run.clone()).await?;
        Ok(kept
            .into_iter()
            .map(|k| (k.header.task.clone(), k))
            .collect())
    }

    /// What was recorded before `effect` ran, unless a reset lost it.
    async fn intent(&self, effect: &EffectId) -> Result<Option<ToolIntent<'static>>, W::Error> {
        let evidence = self.core.session.evidence(effect.clone()).await?;
        Ok(evidence.as_ref().map(saved::read_intent).transpose()?)
    }

    async fn reviews(
        &self,
        host: &dyn RunHost,
        view: &View,
        run: &Run,
    ) -> Result<Vec<Review>, W::Error> {
        let writer = view.session.generation;
        let mut reviews = Vec::new();
        if let SessionStatus::Held { reason, since } = view.session.status {
            reviews.push(Review::Held { reason, since });
        }
        if run.confirmed_under != writer.reset() {
            reviews.push(Review::Unconfirmed);
        }
        if let Phase::Requesting(attempt) = &run.phase
            && !attempt.in_flight(writer)
        {
            reviews.push(Review::Attempt(attempt.clone()));
        }
        for effect in &view.effects {
            let blocks = effect.blocks(writer)
                || effect.run == run.id
                    && effect.is_interrupted_read(writer)
                    && !self.may_repeat(host, effect).await?;
            if blocks {
                reviews.push(Review::Effect(Box::new(effect.clone())));
            }
        }
        Ok(reviews)
    }

    /// Whether today's policy lets an interrupted read run again.
    async fn may_repeat(&self, host: &dyn RunHost, effect: &Effect) -> Result<bool, W::Error> {
        let Some(intent) = self.intent(&effect.id).await? else {
            return Ok(false);
        };
        let call = effective(&intent);
        Ok(host.policy(&call).replay == Replay::Allowed)
    }

    /// One pass from the saved phase to wherever the run stops.
    async fn proceed(&self, host: &dyn RunHost) -> Result<Driven, W::Error> {
        let (view, run) = self.load().await?;
        match &run.phase {
            Phase::Finished { .. } => return self.outcome(view),
            Phase::Cancelling { .. } => return self.cancel(host).await,
            Phase::Ready | Phase::Requesting(_) | Phase::Responded(_) | Phase::Parked { .. } => {},
        }
        let mut reviews = self.reviews(host, &view, &run).await?;
        let (step, head) = self.checkpoint(&run.id).await?;
        if matches!(step, Step::End(_)) {
            // It dispatches nothing more, so no open action holds it up.
            reviews.retain(|review| !matches!(review, Review::Effect(_)));
        }
        if !reviews.is_empty() {
            return Ok(Driven::Review(reviews));
        }
        if let Phase::Parked { wait, .. } = run.phase {
            return Ok(Driven::Parked(wait));
        }
        self.core.live().head = run.head;
        let state = match step {
            Step::End(end) => return self.finish(host, end).await,
            Step::Start => None,
            Step::Runner(_) => Some(self.state(step, &run.conversation, head).await?),
        };
        let state = self.reopen(state, &run).await?;

        let mut turn = host.turn();
        let recording = Recording::new(host, &self.core, &mut turn);
        let from = match state {
            Some(state) => {
                turn.messages.clear();
                Origin::State(Box::new(state))
            },
            None => Origin::Past(Box::new(self.past(&run).await?)),
        };
        let result = launch(turn, host.catalog(), &recording, from).await;
        drop(recording);
        self.conclude(host, result).await
    }

    /// What a run that has no state yet continues.
    async fn past(&self, run: &Run) -> Result<Past, W::Error> {
        let mut past = match saved_log(&self.core.session, &run.conversation).await? {
            None => Past::default(),
            Some((transcript, entries)) => {
                let past = Past::from_log(&transcript, saved::read_records(&entries)?);
                past.map_err(SavedError::from)?
            },
        };
        past.spend(Duration::from_millis(run.lost_ms));
        Ok(past)
    }

    /// Brings a saved state up to what was recorded since, or completes a step
    /// that lost only its second commit.
    async fn reopen(
        &self,
        state: Option<RunState<'static>>,
        run: &Run,
    ) -> Result<Option<RunState<'static>>, W::Error> {
        let mut state = state;
        if let Phase::Responded(response) = &run.phase {
            if response.tasks().is_empty() {
                self.core.advance(None, None).await?;
            } else {
                let state = state.as_mut().ok_or(Rejection::RecordsDisagree)?;
                self.reopen_batch(state, run, response).await?;
            }
        }
        if let Some(state) = &mut state {
            // Last, because a settled call can cover some of the same time.
            state.spend(Duration::from_millis(run.lost_ms));
        }
        Ok(state)
    }

    async fn reopen_batch(
        &self,
        state: &mut RunState<'static>,
        run: &Run,
        response: &Response,
    ) -> Result<(), W::Error> {
        let kept = self.kept(&run.id).await?;
        let mut calls = HashMap::new();
        for task in response.tasks() {
            let call = Call {
                task: task.id.clone(),
                effect: None,
            };
            calls.insert(task.call.clone(), call);
            let kept = kept.get(&task.id);
            match &task.state {
                TaskState::Pending => {
                    let intent = kept.filter(|kept| kept.header.kind == KeptKind::Intent);
                    let Some(kept) = intent else {
                        continue;
                    };
                    let intent = saved::read_intent(&kept.payload)?;
                    state.retry(&intent).map_err(SavedError::from)?;
                },
                TaskState::Ran | TaskState::NotRun => {
                    let kept = kept.ok_or(Rejection::RecordsDisagree)?;
                    let settled = saved::read_result(kept)?;
                    state.settle(settled).map_err(SavedError::from)?;
                },
                TaskState::Open { effect } => {
                    let intent = self.intent(effect).await?;
                    let intent = intent.ok_or(Rejection::RecordsDisagree)?;
                    state.retry(&intent).map_err(SavedError::from)?;
                },
            }
        }
        self.core.live().calls = calls;
        Ok(())
    }

    /// Records how the runner ended, and ends the run if that is certain.
    async fn conclude(
        &self,
        host: &dyn RunHost,
        result: moonkit_harness::Result<AgentRunResult>,
    ) -> Result<Driven, W::Error> {
        use moonkit_harness::Error;
        let refused = self.core.live().failure.take();
        if let Some(error) = refused {
            if error.is_open() {
                self.end_dropped_work(None).await?;
            }
            return Err(error);
        }
        let error = match result {
            Ok(result) => {
                let end = End::completed(result);
                self.end_dropped_work(Some(end.save()?)).await?;
                return self.finish(host, end).await;
            },
            Err(error) => error,
        };
        let end = failure(&error).map(End::Failed);
        let saved = end.as_ref().map(End::save).transpose()?;
        self.end_dropped_work(saved).await?;
        if matches!(error, Error::Cancelled) {
            let run = self.core.run.clone();
            self.core.commit(Transition::Stop { run }).await?;
            return self.cancel(host).await;
        }
        if matches!(error, Error::Timeout) {
            // An answer about what was lost would start the run again, with
            // the time it had when it was last saved.
            return self.finish(host, End::Failed(Failure::Deadline)).await;
        }
        let (view, run) = self.load().await?;
        let reviews = self.reviews(host, &view, &run).await?;
        if !reviews.is_empty() {
            return Ok(Driven::Review(reviews));
        }
        let Some(end) = end else {
            return Err(DriveError::Runner(error));
        };
        self.finish(host, end).await
    }

    /// Turns a refusal into the state it describes, if there is one.
    async fn explain(
        &self,
        host: &dyn RunHost,
        error: DriveError<W::Error>,
    ) -> Result<Driven, W::Error> {
        match error.rejection() {
            // Stop was committed first.
            Some(Rejection::Cancelling) => return self.cancel(host).await,
            Some(Rejection::HeadChanged { .. }) => {
                let reason = HoldReason::HeadChanged;
                self.core.commit(Transition::Hold { reason }).await?;
            },
            Some(_) => {},
            None => return Err(error),
        }
        let (view, run) = self.load().await?;
        let reviews = self.reviews(host, &view, &run).await?;
        if reviews.is_empty() {
            return Err(error);
        }
        Ok(Driven::Review(reviews))
    }

    /// Lets the reads this writer no longer runs run again, as they would
    /// after a crash. A stopped run has no use for them.
    async fn drop_reads(&self, host: &dyn RunHost) -> Result<(), W::Error> {
        let (view, run) = self.load().await?;
        if !matches!(run.phase, Phase::Responded(_)) {
            return Ok(());
        }
        let writer = view.session.generation;
        for effect in &view.effects {
            let dropped = effect.run == run.id
                && effect.in_flight(writer)
                && effect.replay == Replay::Allowed;
            if !dropped || !self.may_repeat(host, effect).await? {
                continue;
            }
            self.answer(Transition::DropRead {
                run: run.id.clone(),
                effect: effect.id.clone(),
            })
            .await?;
        }
        Ok(())
    }

    /// Records the end of what this writer had running and no longer does. A
    /// response that arrived keeps its usage, and `state` says how the run
    /// goes on from it. Anything else may have happened.
    async fn end_dropped_work(&self, state: Option<Payload>) -> Result<(), W::Error> {
        let (view, run) = self.load().await?;
        let writer = view.session.generation;
        let open = match &run.phase {
            Phase::Requesting(attempt)
            | Phase::Cancelling {
                work: Draining::Request(attempt),
                ..
            } => Some(attempt),
            Phase::Ready
            | Phase::Responded(_)
            | Phase::Parked { .. }
            | Phase::Cancelling {
                work: Draining::Nothing | Draining::Batch(_),
                ..
            }
            | Phase::Finished { .. } => None,
        };
        if let Some(attempt) = open.filter(|attempt| attempt.in_flight(writer)) {
            let response = self.core.live().attempt.take();
            let response = response.filter(|open| open.number == attempt.number);
            match response.and_then(|open| open.response) {
                Some(response) => {
                    let number = attempt.number;
                    let added = self.core.live().last.take();
                    self.core
                        .take_response(number, response, state, added)
                        .await?;
                },
                None => {
                    let outcome = AttemptOutcome::Uncertain;
                    self.core.end_attempt(attempt.number, outcome).await?;
                },
            }
        }
        for effect in view.effects {
            if effect.run != run.id || !effect.in_flight(writer) {
                continue;
            }
            let Some(intent) = self.intent(&effect.id).await? else {
                continue;
            };
            self.core
                .interrupted(effect.id, effect.replay, intent)
                .await?;
        }
        Ok(())
    }

    async fn cancel(&self, host: &dyn RunHost) -> Result<Driven, W::Error> {
        let (view, run) = self.load().await?;
        let added = self.unfinished(host, &view, &run).await;
        let ending = match readable(added)? {
            Some(added) => Ending::Cancelled { added },
            None => Ending::Unreadable {
                failure: Failure::Internal,
            },
        };
        self.end(ending).await
    }

    async fn finish(&self, host: &dyn RunHost, end: End) -> Result<Driven, W::Error> {
        let ending = match end {
            End::Completed(answer) => Ending::Completed {
                answer: answer.save()?,
                until: host.answer_until(),
                added: None,
            },
            End::Failed(failure) => {
                let (view, run) = self.load().await?;
                let added = self.unfinished(host, &view, &run).await;
                match readable(added)? {
                    Some(added) => Ending::Failed { failure, added },
                    None => Ending::Unreadable { failure },
                }
            },
        };
        self.end(ending).await
    }

    async fn end(&self, ending: Ending) -> Result<Driven, W::Error> {
        let run = self.core.run.clone();
        self.core.commit(Transition::Finish { run, ending }).await?;
        let (view, _) = self.load().await?;
        self.outcome(view)
    }

    fn outcome(&self, view: View) -> Result<Driven, W::Error> {
        match view.receipt.map(|receipt| receipt.state) {
            Some(ReceiptState::Settled(outcome)) => {
                Ok(Driven::Finished(outcome.at((self.core.clock)())))
            },
            Some(ReceiptState::Active) | None => Err(Rejection::RecordsDisagree.into()),
        }
    }

    /// Closes a batch that did not complete, so that the next run finds the
    /// response in the log with a result for every call.
    async fn unfinished(
        &self,
        host: &dyn RunHost,
        view: &View,
        run: &Run,
    ) -> Result<Option<Addition>, W::Error> {
        let Some(response) = last_batch(&run.phase) else {
            return Ok(None);
        };
        if response.tasks().is_empty() {
            return Ok(None);
        }
        let live = view.conversation.as_ref().map(|c| &c.state);
        // Nothing can follow a history that changed under the run.
        let follows =
            matches!(live, Some(ConversationState::Live { head, .. }) if *head == run.head);
        if !follows {
            return Ok(None);
        }
        let (step, head) = self.checkpoint(&run.id).await?;
        let mut state = self.state(step, &run.conversation, head).await?;
        let kept = self.kept(&run.id).await?;
        let mut notices = HashMap::new();
        for task in response.tasks() {
            let told = task.told(&view.effects);
            if let Some(notice) = told.notice() {
                notices.insert(task.call.as_str(), notice);
                continue;
            }
            let kept = kept.get(&task.id).ok_or(Rejection::RecordsDisagree)?;
            let settled = saved::read_result(kept)?;
            state.settle(settled).map_err(SavedError::from)?;
        }
        let unknown = Told::Unknown.notice().unwrap_or_default();
        let notice = |call: &ToolCall| notices.get(call.id.as_str()).copied().unwrap_or(unknown);
        let closed = state.close_recorded(host, |call| notice(call).into()).await;
        let (_, transcript) = closed.map_err(SavedError::from)?;
        Ok(Some(Addition {
            head: run.head,
            entries: saved::records(&transcript),
            log: saved::log(&transcript)?,
            steering: Vec::new(),
        }))
    }
}
