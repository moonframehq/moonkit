//! What a turn needs to continue in another process. Borrow everything when
//! saving, so a recorder decides whether history is ever copied.
use std::{borrow::Cow, collections::BTreeSet, fmt, time::Duration};

use {
    async_trait::async_trait,
    moonkit_llm::{ChatMessage, CompletionResponse, ProviderIdentity, ToolCall, Usage},
    serde::{Deserialize, Serialize, de::DeserializeOwned},
};

use crate::{
    AgentLoopLimits, Host, Result, SettledTool, StateError, ToolIntent, ToolOutcome, Turn,
    chain::ChainState,
    child::Tally,
    context::OmittedImages,
    cooldown::{Cooldown, Destination},
    history::Origins,
    registry::Visible,
    settled::Spent,
    tool_loop_detector::ToolLoopDetector,
    tools,
    transcript::{Conversation, Owners, Replay, Transcript, call_ids},
};

/// Receives the run at each step boundary. Opt in with
/// [crate::Host::run_recorder].
#[async_trait]
pub trait RunRecorder: Send + Sync {
    /// Called in order, never concurrently within a run, and before the
    /// step it describes. An error stops the turn before that dispatch.
    /// Store [RunState::to_step] and the [Transcript::changes] of
    /// [RunState::transcript] together, or neither. Cancellation drops the
    /// call, and the run may continue from whatever was stored.
    /// The time spent here counts towards the turn's timeout.
    async fn record(&self, state: &RunState<'_>) -> Result<()>;

    /// A call is validated, approved and about to run. An error prevents
    /// that, and stops the turn once the calls already running have settled.
    /// Calls of one batch can overlap. Searching a lazy catalog has no
    /// effect, and a refused call does not run, so neither has an intent.
    async fn tool_intended(&self, _intent: &ToolIntent<'_>) -> Result<()> {
        Ok(())
    }

    /// A call ended, in completion order and before any observer hears of
    /// it. Refused calls settle too. An error stops the turn like the one
    /// above. Cancelling or timing out the turn drops running calls without
    /// this callback, which leaves their intents uncertain.
    async fn tool_settled(&self, _settled: &SettledTool<'_>) -> Result<()> {
        Ok(())
    }

    /// The answer is complete. Called at the very end, just before the
    /// [crate::AgentRunResult] is returned, with the messages added since the
    /// last state. Keep the changes to store them with that result: the log
    /// then reads as its messages. A run that fails has no such call.
    fn finished(&self, _transcript: &Transcript) {}

    /// Whether the model may go on after this call ended uncertain, seeing
    /// it as failed. Allow it only where running twice is harmless, such as
    /// for a read that timed out.
    fn accepts_uncertain(&self, _call: &ToolCall) -> bool {
        false
    }
}

/// A turn between two steps, with the original limits and everything spent
/// so far. Its conversation is a log of its own, named by
/// [Self::transcript]. Private: it holds the conversation, reasoning and opaque provider
/// metadata. Never log it, show it or send it anywhere. It holds no
/// credentials, since providers, tools and the host are supplied again.
#[derive(Clone, Serialize, Deserialize)]
pub struct RunState<'a> {
    pub(crate) version: u64,
    pub(crate) next: NextStep<'a>,
    /// Model and tool time, without any time spent parked.
    pub(crate) active: Duration,
    pub(crate) limits: Cow<'a, AgentLoopLimits>,
    /// Names the log that holds the fields below.
    pub(crate) transcript: Cow<'a, Transcript>,
    #[serde(skip)]
    pub(crate) messages: Cow<'a, [ChatMessage]>,
    /// Who they belong to, if read back from the log.
    #[serde(skip)]
    pub(crate) owners: Option<Owners>,
    /// Only where the images are. The log has them.
    pub(crate) trimmed: Vec<(usize, usize)>,
    #[serde(skip, default)]
    pub(crate) omitted: Cow<'a, OmittedImages>,
    pub(crate) progress: Cow<'a, Progress>,
    pub(crate) chain: Cow<'a, ChainState>,
    pub(crate) tools: Visible,
    pub(crate) children: Tally,
    pub(crate) destinations: Vec<Destination>,
    pub(crate) cooldowns: Vec<Cooldown>,
}

/// The only step a saved run may take next.
#[derive(Clone, Serialize, Deserialize)]
pub enum NextStep<'a> {
    /// A tool batch is complete, with interventions and steering, or a
    /// response without tools was answered with a request to go on.
    CallModel,
    /// A response is accepted and counted. Its tools ran only as far as
    /// [RunState::settle] says.
    RunTools(PendingTools<'a>),
}

/// An accepted response that is not in the conversation yet.
#[derive(Clone, Serialize, Deserialize)]
pub struct PendingTools<'a> {
    pub(crate) response: Cow<'a, CompletionResponse>,
    pub(crate) identity: Cow<'a, ProviderIdentity>,
    pub(crate) offered: Offered,
    /// Whether the destination accepted images.
    pub(crate) vision: bool,
    pub(crate) settled: Vec<SettledTool<'a>>,
}

impl PendingTools<'_> {
    /// In model order, before validation, hooks or approval. Their metadata
    /// is private to [Self::provider].
    #[must_use]
    pub fn calls(&self) -> &[ToolCall] {
        &self.response.tool_calls
    }

    /// The destination that answered.
    #[must_use]
    pub fn provider(&self) -> &ProviderIdentity {
        &self.identity
    }

    /// Whether `call_id` is a call of this response that has not settled.
    fn check_open<'i>(
        &self,
        call_id: &str,
        mut settled: impl Iterator<Item = &'i str>,
    ) -> Result<&ToolCall, StateError> {
        let Some(call) = self.calls().iter().find(|call| call.id == call_id) else {
            return Err(StateError::UnknownCall {
                call_id: call_id.into(),
            });
        };
        if settled.any(|id| id == call_id) {
            return Err(StateError::SettledTwice {
                call_id: call_id.into(),
            });
        }
        Ok(call)
    }

    fn check_settled(&self) -> Result<(), StateError> {
        for (index, settled) in self.settled.iter().enumerate() {
            let earlier = self.settled[..index]
                .iter()
                .map(|settled| &*settled.call.id);
            self.check_open(&settled.call.id, earlier)?;
        }
        Ok(())
    }
}

/// What the request that led to a response let the model call.
#[derive(Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) enum Offered {
    Visible,
    /// The loop detector withheld every tool from that request.
    Nothing,
}

/// The turn loop's own counters and one-time decisions.
#[derive(Clone, Serialize, Deserialize)]
pub(crate) struct Progress {
    pub iteration: usize,
    pub tool_calls: usize,
    pub nudges: usize,
    pub malformed_retried: bool,
    pub empty_name_retried: bool,
    pub last_answer: String,
    /// How many messages the run began with. Every later call is its own.
    pub start: usize,
    #[serde(skip)]
    pub seen: BTreeSet<String>,
    pub last_image: Option<usize>,
    pub detector: ToolLoopDetector,
}

impl Progress {
    pub fn new(limits: &AgentLoopLimits) -> Self {
        Self {
            iteration: 0,
            tool_calls: 0,
            nudges: 0,
            malformed_retried: false,
            empty_name_retried: false,
            last_answer: String::new(),
            start: 0,
            seen: BTreeSet::new(),
            last_image: None,
            detector: ToolLoopDetector::new(limits.loop_detector_window, true),
        }
    }
}

/// A conversation that gets no further step.
struct End {
    messages: Vec<ChatMessage>,
    origins: Origins,
    omitted: OmittedImages,
    last_image: Option<usize>,
}

impl End {
    fn conversation(&self) -> Conversation<'_> {
        Conversation {
            messages: &self.messages,
            origins: &self.origins,
            omitted: &self.omitted,
            last_image: self.last_image,
            // No request will need one again.
            summary: None,
        }
    }
}

impl<'a> RunState<'a> {
    /// Keep the outcome of one call of the saved batch. It is not validated,
    /// approved or run again, and takes its place in model order.
    pub fn settle(&mut self, settled: SettledTool<'a>) -> Result<(), StateError> {
        self.open_call(&settled.call.id)?;
        self.merge(&settled.spent);
        if let NextStep::RunTools(pending) = &mut self.next {
            pending.settled.push(settled);
        }
        Ok(())
    }

    /// The outcome of an open call whose intent was lost, as a lookup or a
    /// person established it. Pass it to [Self::settle]. It claims no time
    /// or usage, and the call keeps the name and arguments the model wrote.
    /// Prefer [ToolIntent::interrupted] while there is an intent.
    pub fn found(
        &self,
        call_id: &str,
        outcome: ToolOutcome,
    ) -> Result<SettledTool<'static>, StateError> {
        let call = self.open_call(call_id)?;
        Ok(SettledTool {
            version: RunState::VERSION,
            call: Cow::Owned(ToolCall {
                metadata: None,
                ..call.clone()
            }),
            reply: Cow::Owned(outcome.into()),
            spent: Spent {
                active: Duration::ZERO,
                children: Tally::default(),
            },
        })
    }

    /// End a run without another step, and return its whole conversation as
    /// [Host::checkpoint] shows it after a complete batch. Nothing runs and
    /// nothing else is needed: no provider, tool, approval or time left.
    ///
    /// Settled calls keep their results. An open or uncertain one fails with
    /// the text from `answer`, which sees the call without its metadata. Only
    /// [Host::tool_result_persist] is called, for every result of the batch
    /// in model order, and no event is sent. Without a pending batch this is
    /// the conversation as saved.
    ///
    /// Reasoning and metadata of the destination that answered last stay in,
    /// as in any checkpoint. Those of every other are removed. Call
    /// [crate::portable_history] before continuing with another destination
    /// or account, such as when that one is gone.
    pub async fn close(
        self,
        host: &dyn Host,
        answer: impl FnMut(&ToolCall) -> String + Send,
    ) -> Vec<ChatMessage> {
        let mut end = self.end(host, answer).await;
        end.origins
            .prepare(&mut end.messages, end.origins.current());
        end.omitted.restore(&mut end.messages);
        end.messages
    }

    /// [Self::close], with the last records of the log: store the changes,
    /// and [Transcript::history] gives the same messages.
    pub async fn close_recorded(
        self,
        host: &dyn Host,
        answer: impl FnMut(&ToolCall) -> String + Send,
    ) -> Result<(Vec<ChatMessage>, Transcript), StateError> {
        let mut transcript = self.transcript.clone().into_owned();
        let mut end = self.end(host, answer).await;
        transcript.update(&end.conversation())?;
        end.origins
            .prepare(&mut end.messages, end.origins.current());
        end.omitted.restore(&mut end.messages);
        Ok((end.messages, transcript))
    }

    async fn end(self, host: &dyn Host, answer: impl FnMut(&ToolCall) -> String + Send) -> End {
        let mut messages = self.messages.into_owned();
        let mut origins = self.chain.into_owned().origins;
        let mut last_image = self.progress.last_image;
        if let NextStep::RunTools(pending) = self.next {
            let mut response = pending.response.into_owned();
            let replies = tools::close(
                host,
                &mut response.tool_calls,
                pending.settled,
                answer,
                pending.vision,
                self.limits.max_tool_result_bytes,
            )
            .await;
            tools::append(
                &mut messages,
                &mut origins,
                &mut last_image,
                &response,
                replies,
            );
        }
        End {
            messages,
            origins,
            omitted: self.omitted.into_owned(),
            last_image,
        }
    }

    /// Let a call that was interrupted run again, after a new approval. Only
    /// the host can tell that this is safe. The state keeps what the first
    /// attempt is known to have used.
    pub fn retry(&mut self, intent: &ToolIntent<'_>) -> Result<(), StateError> {
        self.open_call(&intent.call.id)?;
        self.merge(&intent.spent);
        Ok(())
    }

    fn open_call(&self, call_id: &str) -> Result<&ToolCall, StateError> {
        let NextStep::RunTools(pending) = &self.next else {
            return Err(StateError::UnknownCall {
                call_id: call_id.into(),
            });
        };
        let settled = pending.settled.iter().map(|settled| &*settled.call.id);
        pending.check_open(call_id, settled)
    }

    /// Add active time that no saved state knows of, such as that of a
    /// request whose answer was lost. Settle and retry saved calls first:
    /// their totals may cover the same time. The saved timeout stays in
    /// force, so a run with none left ends before anything is dispatched.
    pub fn spend(&mut self, active: Duration) {
        self.active = self.active.saturating_add(active);
    }

    fn merge(&mut self, spent: &Spent) {
        self.active = self.active.max(spent.active);
        self.children.merge(&spent.children);
    }
}

impl RunState<'_> {
    /// The format this build writes, and the only one it reads. Intents and
    /// settled calls share it.
    pub const VERSION: u64 = 1;

    /// The state without its conversation. Its size does not grow with the
    /// run, apart from the pending response. Read it with [Self::from_step]
    /// and the log that [Self::transcript] names.
    pub fn to_step(&self) -> Result<Vec<u8>, StateError> {
        encode(self)
    }

    /// The conversation's log, with what this save adds to it.
    #[must_use]
    pub fn transcript(&self) -> &Transcript {
        &self.transcript
    }

    fn conversation(&self) -> Conversation<'_> {
        Conversation {
            messages: &self.messages,
            origins: &self.chain.origins,
            omitted: &self.omitted,
            last_image: self.progress.last_image,
            summary: self.chain.compacted.as_ref(),
        }
    }

    #[must_use]
    pub fn next_step(&self) -> &NextStep<'_> {
        &self.next
    }

    /// Model responses accepted so far.
    #[must_use]
    pub fn iterations(&self) -> usize {
        self.progress.iteration
    }

    /// Calls requested so far, including those of a pending batch.
    #[must_use]
    pub fn tool_calls_made(&self) -> usize {
        self.progress.tool_calls
    }

    /// Everything spent so far, including by children.
    #[must_use]
    pub fn usage(&self) -> Usage {
        self.chain.usage.saturating_add(&self.children.usage)
    }

    #[must_use]
    pub fn active_time(&self) -> Duration {
        self.active
    }

    /// Tell a saved run how long it was parked, by the host's wall clock.
    /// This only shortens provider cooldowns. Without it a resumed run
    /// serves out a Retry-After that may have long passed.
    pub fn parked_for(&mut self, time: Duration) {
        for cooldown in &mut self.cooldowns {
            cooldown.elapse(time);
        }
    }

    fn is_consistent(&self) -> bool {
        let messages = self.messages.len();
        let pending = match &self.next {
            NextStep::CallModel => true,
            NextStep::RunTools(pending) => !pending.calls().is_empty(),
        };
        pending
            && messages > 0
            && self.progress.iteration > 0
            && self.progress.last_image.is_none_or(|at| at < messages)
            && self.chain.is_consistent(messages, self.destinations.len())
    }

    /// Refuse to hand history that is private to one destination to another.
    pub(crate) fn check_destinations(&self, turn: &Turn) -> Result<(), StateError> {
        // An earlier run's destination can be gone. Its messages are then
        // nobody's, unlike those of this run.
        let slots: BTreeSet<_> = match &self.owners {
            Some(owners) => owners
                .slots()
                .chain([0, self.chain.origins.current()])
                .collect(),
            None => self.chain.origins.owners().collect(),
        };
        for slot in slots {
            let Some(saved) = self.destinations.get(slot) else {
                return Err(StateError::Inconsistent);
            };
            let supplied = turn
                .destinations()
                .nth(slot)
                .map(|provider| Destination::new(provider.as_ref()));
            if supplied.as_ref() != Some(saved) {
                return Err(StateError::Destination {
                    slot,
                    saved: saved.identity.clone(),
                    supplied: supplied.map(|destination| destination.identity),
                });
            }
        }
        Ok(())
    }
}

impl RunState<'static> {
    /// Put a state from [RunState::to_step] together again with its log: all
    /// the [Transcript::changes] stored up to and with it, in order. Any
    /// other log is refused.
    pub fn from_step<R: AsRef<[u8]>>(
        step: &[u8],
        log: impl IntoIterator<Item = R>,
    ) -> Result<Self, StateError> {
        let state: Self = decode(step)?;
        let replay = state.transcript.replay(log)?;
        state.with_log(replay)
    }

    fn with_log(self, replay: Replay) -> Result<Self, StateError> {
        let Replay {
            mut messages,
            owners,
            past,
            summary,
        } = replay;
        let origins = owners.origins(self.transcript.slot(), past);
        let omitted =
            OmittedImages::take(&mut messages, &self.trimmed).ok_or(StateError::Inconsistent)?;
        let mut progress = self.progress.into_owned();
        let own = messages
            .get(progress.start..)
            .ok_or(StateError::Inconsistent)?;
        let pending = match &self.next {
            NextStep::CallModel => &[],
            NextStep::RunTools(pending) => pending.calls(),
        };
        progress.seen = call_ids(own, pending.iter().map(|call| &*call.id))?;
        let mut chain = self.chain.into_owned();
        chain.origins = origins;
        chain.compacted = summary;
        let mut state = Self {
            messages: Cow::Owned(messages),
            owners: Some(owners),
            omitted: Cow::Owned(omitted),
            progress: Cow::Owned(progress),
            chain: Cow::Owned(chain),
            ..self
        };
        let mut transcript = state.transcript.into_owned();
        state.transcript = Cow::default();
        transcript.resume(&state.conversation());
        state.transcript = Cow::Owned(transcript);
        if !state.is_consistent() {
            return Err(StateError::Inconsistent);
        }
        if let NextStep::RunTools(pending) = &state.next {
            pending.check_settled()?;
        }
        Ok(state)
    }
}

pub(crate) fn encode(value: &impl Serialize) -> Result<Vec<u8>, StateError> {
    serde_json::to_vec(value).map_err(|_| StateError::Encode)
}

pub(crate) fn decode<T: DeserializeOwned>(bytes: &[u8]) -> Result<T, StateError> {
    #[derive(Deserialize)]
    struct Header {
        version: u64,
    }
    // Another version may share nothing but this field.
    let Header { version } = serde_json::from_slice(bytes).map_err(StateError::malformed)?;
    if version != RunState::VERSION {
        return Err(StateError::UnsupportedVersion(version));
    }
    serde_json::from_slice(bytes).map_err(StateError::malformed)
}

impl fmt::Debug for RunState<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("RunState")
            .field("version", &self.version)
            .field("next", &self.next)
            .field("iterations", &self.iterations())
            .field("active", &self.active)
            .finish_non_exhaustive()
    }
}

impl fmt::Debug for NextStep<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::CallModel => f.write_str("CallModel"),
            Self::RunTools(pending) => f
                .debug_struct("RunTools")
                .field("calls", &pending.calls().len())
                .field("settled", &pending.settled.len())
                .finish_non_exhaustive(),
        }
    }
}
