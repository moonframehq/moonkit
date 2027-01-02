//! The commits of one run, and what this process knows between them.

use {
    super::{Clock, DriveError, Result, saved},
    crate::durable::{
        Addition, AttemptOutcome, Budget, Commit, Destination, Effect, EffectId, EffectState, Head,
        Intent, Payload, QueueId, Rejection, Replay, Reply, Responded, Response, RunId,
        StoreWriter, TaskId, ToolOutcome, Transition, WriteSession,
    },
    moonkit_harness::{Certainty, RunState, SettledTool, ToolIntent, Transcript},
    moonkit_llm::{CompletionResponse, Usage},
    std::{
        collections::HashMap,
        sync::{Arc, Mutex, MutexGuard, PoisonError},
    },
    tokio::sync::watch,
};

pub(super) struct Core<W: StoreWriter> {
    pub session: Arc<WriteSession<W>>,
    pub run: RunId,
    pub clock: Clock,
    pub signal: watch::Sender<Signal>,
    live: Mutex<Live<W::Error>>,
}

/// When a stopped run may drop what it is doing.
#[derive(Clone, Copy, Debug, Default)]
pub(super) struct Signal {
    pub stopped: bool,
    /// Calls between their intent and their outcome.
    pub running: usize,
}

pub(super) struct Live<E> {
    pub head: Head,
    /// What a run that completed adds, until a commit takes it.
    pub last: Option<Addition>,
    pub steering: Vec<QueueId>,
    pub attempt: Option<Open>,
    /// The calls of the current batch, by the model's id.
    pub calls: HashMap<String, Call>,
    /// The first thing that went wrong here. The runner only hears that
    /// something did.
    pub failure: Option<DriveError<E>>,
}

/// A request without a recorded end.
pub(super) struct Open {
    pub number: u32,
    pub response: Option<CompletionResponse>,
}

/// Whether a call whose intent is saved may run.
#[must_use]
pub(super) enum Clearance {
    Start,
    /// Stop came first. The call is recorded as not run.
    Stopped,
}

pub(super) struct Call {
    pub task: TaskId,
    pub effect: Option<(EffectId, Replay)>,
}

impl<E> Default for Live<E> {
    fn default() -> Self {
        Self {
            head: Head::default(),
            last: None,
            steering: Vec::new(),
            attempt: None,
            calls: HashMap::new(),
            failure: None,
        }
    }
}

impl<E> Live<E> {
    /// Ends the open request here, if it was answered.
    fn take_answer(&mut self) -> Option<(u32, CompletionResponse)> {
        let open = self.attempt.take()?;
        let response = open.response?;
        Some((open.number, response))
    }

    /// What `transcript` adds to the log since the last commit, if anything.
    fn addition(&self, transcript: &Transcript) -> Result<Option<Addition>, E> {
        let Some(first) = transcript.changes().first() else {
            return Ok(None);
        };
        // Each record counts on all before it.
        if first.index() != self.head.0 {
            return Err(Rejection::RecordsDisagree.into());
        }
        Ok(Some(Addition {
            head: self.head,
            entries: saved::records(transcript),
            log: saved::log(transcript)?,
            steering: self.steering.clone(),
        }))
    }

    /// The log has `entries` more.
    fn added(&mut self, entries: usize) {
        self.head = self.head.after(entries);
        if entries > 0 {
            self.steering.clear();
        }
    }
}

/// How many entries a commit would add.
fn count(added: Option<&Addition>) -> usize {
    added.map_or(0, |added| added.entries.len())
}

/// A response of which only `usage` is known or needed.
fn only_usage(usage: &Usage) -> CompletionResponse {
    CompletionResponse {
        text: None,
        reasoning: None,
        tool_calls: Vec::new(),
        usage: usage.clone(),
    }
}

/// Takes a response in without its calls, which will never run.
fn without_calls(response: CompletionResponse) -> Response {
    let response = CompletionResponse {
        tool_calls: Vec::new(),
        ..response
    };
    Response::new(&response, TaskId::random)
}

impl<W: StoreWriter> Core<W> {
    pub fn new(session: Arc<WriteSession<W>>, run: RunId, clock: Clock) -> Self {
        Self {
            session,
            run,
            clock,
            signal: watch::Sender::default(),
            live: Mutex::default(),
        }
    }

    pub fn live(&self) -> MutexGuard<'_, Live<W::Error>> {
        self.live.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Forgets an execution that was dropped.
    pub fn reset(&self) {
        *self.live() = Live::default();
        self.signal.send_replace(Signal::default());
    }

    pub async fn commit(&self, transition: Transition) -> Result<Reply, W::Error> {
        let commit = Commit {
            writer: self.session.generation(),
            at: (self.clock)(),
            transition,
        };
        Ok(self.session.commit(commit).await?.reply)
    }

    /// Keeps the cause and gives the runner an error that quotes nothing.
    pub fn fail(&self, error: DriveError<W::Error>) -> moonkit_harness::Error {
        self.live().failure.get_or_insert(error);
        moonkit_harness::Error::Blocked("the run could not be recorded".into())
    }

    pub async fn begin(&self, destination: Destination) -> Result<u32, W::Error> {
        let head = self.live().head;
        let reply = self
            .commit(Transition::BeginAttempt {
                run: self.run.clone(),
                head,
                destination,
                budget: Budget::default(),
            })
            .await?;
        let Reply::Attempt(number) = reply else {
            return Err(Rejection::RecordsDisagree.into());
        };
        self.live().attempt = Some(Open {
            number,
            response: None,
        });
        Ok(number)
    }

    pub async fn end_attempt(&self, attempt: u32, outcome: AttemptOutcome) -> Result<(), W::Error> {
        self.commit(Transition::RecordAttempt {
            run: self.run.clone(),
            attempt,
            outcome,
        })
        .await?;
        self.live().attempt = None;
        Ok(())
    }

    /// The request certainly was not accepted, so another may follow.
    pub async fn not_accepted(&self, attempt: u32) -> Result<(), W::Error> {
        // Nothing changed since the last saved state.
        self.end_attempt(attempt, AttemptOutcome::NotAccepted { state: None })
            .await
    }

    /// The provider is done with a request. The runner hands the response over
    /// later, unless it cannot use one that is empty or malformed.
    pub fn answered(&self, attempt: u32, usage: &Usage) {
        let mut live = self.live();
        let open = live.attempt.as_mut();
        if let Some(open) = open.filter(|open| open.number == attempt) {
            open.response = Some(only_usage(usage));
        }
    }

    /// Ends a request with a response whose calls, if any, never run.
    pub async fn take_response(
        &self,
        attempt: u32,
        response: CompletionResponse,
        state: Option<Payload>,
        added: Option<Addition>,
    ) -> Result<(), W::Error> {
        self.respond(attempt, without_calls(response), state, added)
            .await
    }

    async fn respond(
        &self,
        attempt: u32,
        response: Response,
        state: Option<Payload>,
        added: Option<Addition>,
    ) -> Result<(), W::Error> {
        let entries = count(added.as_ref());
        let responded = Responded {
            response,
            state,
            added,
        };
        self.end_attempt(attempt, AttemptOutcome::Responded(responded))
            .await?;
        self.live().added(entries);
        Ok(())
    }

    /// Counts a request that only served the next one, such as a summary.
    pub async fn take_auxiliary(&self, attempt: u32, usage: &Usage) -> Result<(), W::Error> {
        self.take_response(attempt, only_usage(usage), None, None)
            .await?;
        self.advance(None, None).await
    }

    /// Saves `state`, which counts every response so far, and what it adds to
    /// the log. They only go together.
    fn step(&self, state: &RunState<'_>) -> Result<(Payload, Option<Addition>), W::Error> {
        let live = self.live();
        let added = live.addition(state.transcript())?;
        Ok((saved::Step::runner(state)?, added))
    }

    /// Keeps the last records of a run that completed, for the commit of its
    /// last response.
    pub fn finished(&self, transcript: &Transcript) -> Result<(), W::Error> {
        let mut live = self.live();
        live.last = live.addition(transcript)?;
        Ok(())
    }

    /// [`RunRecorder::record`](moonkit_harness::RunRecorder::record) with a
    /// batch: the response is saved before any of its tools run.
    pub async fn take_batch(&self, state: &RunState<'_>) -> Result<(), W::Error> {
        let answer = self.live().take_answer();
        let (number, response) = answer.ok_or(Rejection::RecordsDisagree)?;
        let response = Response::new(&response, TaskId::random);
        let calls = response.tasks().iter().map(|task| {
            let call = Call {
                task: task.id.clone(),
                effect: None,
            };
            (task.call.clone(), call)
        });
        let calls = calls.collect();
        let (state, added) = self.step(state)?;
        self.respond(number, response, Some(state), added).await?;
        self.live().calls = calls;
        Ok(())
    }

    /// The same before a request: after a batch, or after a response that
    /// only asked the model to go on.
    pub async fn take_step(&self, state: &RunState<'_>) -> Result<(), W::Error> {
        let answer = self.live().take_answer();
        let (state, added) = self.step(state)?;
        let Some((number, response)) = answer else {
            return self.advance(Some(state), added).await;
        };
        self.take_response(number, response, Some(state), added)
            .await?;
        self.advance(None, None).await
    }

    /// Takes the run past its batch. Without `state` it goes on from the one
    /// saved last.
    pub async fn advance(
        &self,
        state: Option<Payload>,
        added: Option<Addition>,
    ) -> Result<(), W::Error> {
        let entries = count(added.as_ref());
        let head = self.live().head;
        self.commit(Transition::Advance {
            run: self.run.clone(),
            head,
            state,
            added,
        })
        .await?;
        let mut live = self.live();
        live.added(entries);
        live.calls.clear();
        Ok(())
    }

    /// Saves that `call` is about to run. Stop can be committed right after,
    /// while this waits for the store. So it has to be asked once more here:
    /// the runner does not notice it while another call is still running.
    pub async fn intend(
        &self,
        intent: Intent,
        call: &ToolIntent<'_>,
    ) -> Result<Clearance, W::Error> {
        let id = &call.call().id;
        let task = self.live().calls.get(id).map(|call| call.task.clone());
        let task = task.ok_or(Rejection::RecordsDisagree)?;
        let (effect, replay) = (intent.effect.clone(), intent.replay);
        self.signal.send_modify(|signal| signal.running += 1);
        let committed = self
            .commit(Transition::IntendTool {
                run: self.run.clone(),
                task,
                intent,
            })
            .await;
        if let Err(error) = committed {
            self.ran();
            return Err(error);
        }
        if self.signal.borrow().stopped {
            let settled = call.clone().not_dispatched();
            let recorded = self.record_tool(effect, replay, &settled).await;
            // Only now, since the runner drops this once nothing runs.
            self.ran();
            return recorded.map(|()| Clearance::Stopped);
        }
        if let Some(call) = self.live().calls.get_mut(id) {
            call.effect = Some((effect, replay));
        }
        Ok(Clearance::Start)
    }

    fn ran(&self) {
        self.signal
            .send_modify(|signal| signal.running = signal.running.saturating_sub(1));
    }

    /// Whether this call changes nothing, so its end need not be known.
    pub fn replays(&self, call: &str) -> bool {
        let live = self.live();
        let effect = live.calls.get(call).and_then(|call| call.effect.as_ref());
        effect.is_some_and(|(_, replay)| *replay == Replay::Allowed)
    }

    pub async fn settle(&self, settled: &SettledTool<'_>) -> Result<(), W::Error> {
        let id = &settled.call().id;
        let call = {
            let live = self.live();
            let call = live.calls.get(id);
            call.map(|call| (call.task.clone(), call.effect.clone()))
        };
        let (task, effect) = call.ok_or(Rejection::RecordsDisagree)?;
        let Some((effect, replay)) = effect else {
            self.commit(Transition::RefuseTool {
                run: self.run.clone(),
                task,
                result: saved::result(settled)?,
            })
            .await?;
            return Ok(());
        };
        if settled.certainty() == Certainty::NotDispatched
            && let Some(call) = self.live().calls.get_mut(id)
        {
            // This can be dropped before the store has it.
            call.effect = None;
        }
        let committed = self.record_tool(effect, replay, settled).await;
        self.ran();
        committed
    }

    async fn record_tool(
        &self,
        effect: EffectId,
        replay: Replay,
        settled: &SettledTool<'_>,
    ) -> Result<(), W::Error> {
        let state = match settled.certainty() {
            Certainty::NotDispatched => EffectState::NotDispatched,
            Certainty::Completed => EffectState::Completed,
            Certainty::Uncertain => EffectState::Uncertain,
        };
        let result = match (state, replay) {
            // The model goes on from this failure, so a resumed batch must
            // accept it too.
            (EffectState::Uncertain, Replay::Allowed) => {
                let error = settled.error().unwrap_or("Tool was interrupted").to_owned();
                let failure = moonkit_harness::ToolOutcome::Failure(error);
                saved::result(&settled.clone().resolved(failure))?
            },
            (EffectState::Uncertain, Replay::Never)
            | (EffectState::NotDispatched | EffectState::Completed, _) => saved::result(settled)?,
        };
        self.commit(Transition::RecordTool {
            run: self.run.clone(),
            effect,
            outcome: ToolOutcome {
                result,
                effect: state,
            },
        })
        .await?;
        Ok(())
    }

    /// Whether a call of this execution was dropped before its intent was
    /// known to be saved. Only then does the runner let it start.
    fn never_began(&self, effect: &Effect) -> bool {
        let live = self.live();
        let call = live.calls.values().find(|call| call.task == effect.task);
        call.is_some_and(|call| call.effect.is_none())
    }

    /// Records a call that was dropped while it ran, or right before.
    pub async fn dropped(
        &self,
        effect: Effect,
        intent: ToolIntent<'static>,
    ) -> Result<(), W::Error> {
        let settled = match self.never_began(&effect) {
            true => intent.not_dispatched(),
            false => intent.interrupted(),
        };
        self.record_tool(effect.id, effect.replay, &settled).await
    }
}
