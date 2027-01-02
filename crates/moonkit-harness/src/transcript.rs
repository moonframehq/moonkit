//! The conversation of a saved run as a log that only grows. The runner
//! knows what it added since the last save, so no save reads the rest again.
use std::{borrow::Cow, collections::BTreeSet, fmt, sync::Arc};

use {
    moonkit_llm::ChatMessage,
    serde::{Deserialize, Serialize},
    sha2::{Digest, Sha256},
};

use crate::{
    RunState, StateError,
    chain::Compacted,
    context::OmittedImages,
    cooldown::Destination,
    history::Origins,
    state::{decode, encode},
};

/// One entry of a saved conversation, never changed once written. Private,
/// like [RunState]: it holds message text, reasoning and provider metadata.
#[derive(Clone, PartialEq, Eq)]
pub struct TranscriptRecord {
    index: u64,
    bytes: Vec<u8>,
}

impl TranscriptRecord {
    /// Its place in the log, counted from zero without gaps.
    #[must_use]
    pub fn index(&self) -> u64 {
        self.index
    }

    #[must_use]
    pub fn bytes(&self) -> &[u8] {
        &self.bytes
    }
}

impl fmt::Debug for TranscriptRecord {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("TranscriptRecord")
            .field("index", &self.index)
            .field("bytes", &self.bytes.len())
            .finish()
    }
}

/// Names the log of a conversation exactly, by its length and a running digest, and
/// carries what the last save added to it. Its own size is fixed.
///
/// A log only grows, so the transcript of an earlier step still names the
/// first [Self::entries] records of a longer one.
#[derive(Clone, Serialize, Deserialize)]
pub struct Transcript {
    version: u64,
    entries: u64,
    /// Each link covers the one before it and the bytes of one record.
    sha256: [u8; 32],
    /// The destination of this run that answered last. It can own no message
    /// yet.
    slot: usize,
    #[serde(skip)]
    changes: Vec<TranscriptRecord>,
    #[serde(skip)]
    logged: Logged,
}

/// What the log already says, in positions of the conversation as it is now.
#[derive(Clone, Default)]
struct Logged {
    messages: usize,
    image: Option<usize>,
    summary: Option<Arc<Compacted>>,
}

#[derive(Serialize, Deserialize)]
enum Entry<'a> {
    /// A run begins. Slots after this refer to these destinations. What came
    /// before is its past, and has no summary or latest image.
    Run(Cow<'a, [Destination]>),
    /// The same run goes on with others. Those that own messages of this run
    /// are still the same.
    Destinations(Cow<'a, [Destination]>),
    /// The host changed the past when the run began.
    Edit(Cow<'a, Edit>),
    /// As the host supplied it, including images omitted from requests.
    Message {
        slot: usize,
        message: Cow<'a, ChatMessage>,
    },
    /// The tool image at this position made room for the next one. A summary
    /// does not outlive that.
    Dropped(usize),
    /// The private prefix that replaces older messages in requests.
    Summary(Option<Cow<'a, Compacted>>),
}

/// Messages of the past that the first destination of a run now owns.
#[derive(Clone, Serialize, Deserialize)]
pub(super) struct Edit {
    pub at: usize,
    pub removed: usize,
    pub added: Vec<ChatMessage>,
}

impl Edit {
    /// Whether it adds a tool call or result, or removed one. `before` is
    /// what it applied to, starting with what it removed.
    pub fn has_calls(&self, before: &[ChatMessage]) -> bool {
        let removed = before.iter().take(self.removed);
        removed.chain(&self.added).any(is_call)
    }
}

/// The parts of a run that its log covers.
pub(super) struct Conversation<'a> {
    pub messages: &'a [ChatMessage],
    pub origins: &'a Origins,
    pub omitted: &'a OmittedImages,
    pub last_image: Option<usize>,
    pub summary: Option<&'a Arc<Compacted>>,
}

/// What a log says, read from its start.
#[derive(Default)]
pub(super) struct Replay {
    pub messages: Vec<ChatMessage>,
    pub owners: Owners,
    /// How many messages come from earlier runs.
    pub past: usize,
    pub summary: Option<Arc<Compacted>>,
}

/// Who each message belongs to, in whichever run it was added.
#[derive(Clone, Default)]
pub(super) struct Owners {
    runs: Vec<Vec<Destination>>,
    /// The run of each message, and the slot there.
    messages: Vec<(usize, usize)>,
}

impl Owners {
    pub fn begin(&mut self, destinations: Vec<Destination>) {
        self.runs.push(destinations);
    }

    /// The destinations of the last run.
    pub fn destinations(&self) -> &[Destination] {
        self.runs.last().map_or(&[], Vec::as_slice)
    }

    /// Replace them for the same run.
    pub fn supply(&mut self, destinations: Vec<Destination>) {
        if let Some(run) = self.runs.last_mut() {
            *run = destinations;
        }
    }

    /// Slots that own messages of the last run itself.
    pub fn slots(&self) -> impl Iterator<Item = usize> + '_ {
        let own = self.messages.iter();
        let own = own.filter(|(run, _)| run + 1 == self.runs.len());
        own.map(|&(_, slot)| slot)
    }

    pub fn edit(&mut self, edit: &Edit) {
        let run = self.runs.len().saturating_sub(1);
        let added = edit.added.iter().map(|_| (run, 0));
        self.messages.splice(edit.at..edit.at + edit.removed, added);
    }

    /// The same in slots of the last run, which `current` answered. An
    /// earlier destination must prove to be one of its own by its scope.
    pub fn origins(&self, current: usize, past: usize) -> Origins {
        let now = self.destinations();
        let slots: Vec<Vec<Option<usize>>> = self
            .runs
            .iter()
            .map(|run| {
                let same = |old: &Destination| {
                    now.iter().position(|new| old.scope.is_some() && new == old)
                };
                run.iter().map(same).collect()
            })
            .collect();
        let mut origins = Origins::new(past);
        for (index, &(run, slot)) in self.messages.iter().enumerate() {
            let slot = if run + 1 == self.runs.len() {
                slot
            } else {
                let now = slots[run].get(slot).copied().flatten();
                now.unwrap_or(Origins::NOBODY)
            };
            origins.answered(index, slot);
        }
        origins.answered(self.messages.len(), current);
        origins
    }
}

impl Default for Transcript {
    fn default() -> Self {
        Self {
            version: RunState::VERSION,
            entries: 0,
            sha256: [0; 32],
            slot: 0,
            changes: Vec::new(),
            logged: Logged::default(),
        }
    }
}

impl Transcript {
    /// The records this save adds, in order. Store them together with the
    /// state or result that comes with them, or neither. Empty once a state is
    /// read back.
    #[must_use]
    pub fn changes(&self) -> &[TranscriptRecord] {
        &self.changes
    }

    /// How many records the whole log has, including [Self::changes].
    #[must_use]
    pub fn entries(&self) -> u64 {
        self.entries
    }

    /// The name alone, without any record. Keep it to read the history of
    /// this step later. A saved [RunState] already contains it.
    pub fn to_vec(&self) -> Result<Vec<u8>, StateError> {
        encode(self)
    }

    /// Read what [Self::to_vec] wrote.
    pub fn from_slice(bytes: &[u8]) -> Result<Self, StateError> {
        decode(bytes)
    }

    /// The conversation as [crate::Host::checkpoint] shows it, and as
    /// [crate::AgentRunResult::messages] does for a finished run. Supply the
    /// first [Self::entries] records, in order and no others.
    pub fn history<R: AsRef<[u8]>>(
        &self,
        log: impl IntoIterator<Item = R>,
    ) -> Result<Vec<ChatMessage>, StateError> {
        let Replay {
            mut messages,
            owners,
            past,
            summary: _,
        } = self.replay(log)?;
        let origins = owners.origins(self.slot, past);
        origins.prepare(&mut messages, self.slot);
        Ok(messages)
    }

    /// The same log for another run, which adds to it from here.
    pub(super) fn continued(&self) -> Self {
        Self {
            version: self.version,
            entries: self.entries,
            sha256: self.sha256,
            ..Self::default()
        }
    }

    pub(super) fn begin(&mut self, destinations: &[Destination]) -> Result<(), StateError> {
        self.push(&Entry::Run(Cow::Borrowed(destinations)))
    }

    pub(super) fn supply(&mut self, destinations: &[Destination]) -> Result<(), StateError> {
        self.push(&Entry::Destinations(Cow::Borrowed(destinations)))
    }

    pub(super) fn edit(&mut self, edit: &Edit) -> Result<(), StateError> {
        self.push(&Entry::Edit(Cow::Borrowed(edit)))
    }

    /// The log already has this many messages.
    pub(super) fn skip(&mut self, messages: usize) {
        self.logged.messages = messages;
    }

    /// The recorder has the changes.
    pub(super) fn saved(&mut self) {
        self.changes.clear();
    }

    /// Log what the run did since the last call. Between two calls it drops
    /// at most one image, before it adds any message that stays.
    pub(super) fn update(&mut self, now: &Conversation<'_>) -> Result<(), StateError> {
        if let Some(previous) = self.logged.image
            && now.last_image != Some(previous)
        {
            self.push(&Entry::Dropped(previous))?;
            self.logged.messages -= 1;
            self.logged.summary = None;
        }
        self.logged.image = now.last_image;
        for index in self.logged.messages..now.messages.len() {
            self.push(&Entry::Message {
                slot: now.origins.owner(index),
                message: now.omitted.original(index, &now.messages[index]),
            })?;
        }
        self.logged.messages = now.messages.len();
        let same = match (&self.logged.summary, now.summary) {
            (None, None) => true,
            (Some(logged), Some(summary)) => Arc::ptr_eq(logged, summary),
            (Some(_), None) | (None, Some(_)) => false,
        };
        if !same {
            let summary = now.summary.map(|summary| Cow::Borrowed(&**summary));
            self.push(&Entry::Summary(summary))?;
            self.logged.summary = now.summary.cloned();
        }
        self.slot = now.origins.current();
        Ok(())
    }

    fn push(&mut self, entry: &Entry<'_>) -> Result<(), StateError> {
        let bytes = encode(entry)?;
        self.sha256 = link(&self.sha256, &bytes);
        self.changes.push(TranscriptRecord {
            index: self.entries,
            bytes,
        });
        self.entries += 1;
        Ok(())
    }

    /// Refuse any other log before reading what is in it.
    pub(super) fn replay<R: AsRef<[u8]>>(
        &self,
        log: impl IntoIterator<Item = R>,
    ) -> Result<Replay, StateError> {
        let log: Vec<R> = log.into_iter().collect();
        let sha256 = log
            .iter()
            .fold([0; 32], |sha256, bytes| link(&sha256, bytes.as_ref()));
        if log.len() as u64 != self.entries || sha256 != self.sha256 {
            return Err(StateError::TranscriptMismatch);
        }
        let mut replay = Replay::default();
        for bytes in &log {
            let entry = serde_json::from_slice(bytes.as_ref()).map_err(StateError::malformed)?;
            match entry {
                Entry::Run(destinations) => {
                    replay.owners.begin(destinations.into_owned());
                    replay.past = replay.messages.len();
                    replay.summary = None;
                },
                Entry::Destinations(destinations) => {
                    replay.owners.supply(destinations.into_owned());
                },
                Entry::Edit(edit) => {
                    let edit = edit.into_owned();
                    let end = edit.at.saturating_add(edit.removed);
                    if end > replay.messages.len() {
                        return Err(StateError::Inconsistent);
                    }
                    replay.owners.edit(&edit);
                    replay.messages.splice(edit.at..end, edit.added);
                    replay.past = replay.messages.len();
                },
                Entry::Message { slot, message } => {
                    let run = replay.owners.runs.len().saturating_sub(1);
                    replay.messages.push(message.into_owned());
                    replay.owners.messages.push((run, slot));
                },
                Entry::Dropped(index) => {
                    if index >= replay.messages.len() {
                        return Err(StateError::Inconsistent);
                    }
                    replay.messages.remove(index);
                    replay.owners.messages.remove(index);
                    replay.summary = None;
                },
                Entry::Summary(summary) => {
                    replay.summary = summary.map(|summary| Arc::new(summary.into_owned()));
                },
            }
        }
        Ok(replay)
    }

    pub(super) fn slot(&self) -> usize {
        self.slot
    }

    /// Treat `now` as logged, so the next save adds only what follows.
    pub(super) fn resume(&mut self, now: &Conversation<'_>) {
        self.logged = Logged {
            messages: now.messages.len(),
            image: now.last_image,
            summary: now.summary.cloned(),
        };
    }
}

fn is_call(message: &ChatMessage) -> bool {
    match message {
        ChatMessage::Assistant { tool_calls, .. } => !tool_calls.is_empty(),
        ChatMessage::Tool { .. } => true,
        ChatMessage::System { .. } | ChatMessage::User { .. } => false,
    }
}

fn link(previous: &[u8; 32], bytes: &[u8]) -> [u8; 32] {
    Sha256::new()
        .chain_update(previous)
        .chain_update(bytes)
        .finalize()
        .into()
}

/// The IDs of every call the run has accepted. Each may be used only once.
pub(super) fn call_ids<'a>(
    messages: &'a [ChatMessage],
    pending: impl Iterator<Item = &'a str>,
) -> Result<BTreeSet<String>, StateError> {
    let mut seen = BTreeSet::new();
    let accepted = messages.iter().flat_map(|message| match message {
        ChatMessage::Assistant { tool_calls, .. } => tool_calls.as_slice(),
        ChatMessage::System { .. } | ChatMessage::User { .. } | ChatMessage::Tool { .. } => &[],
    });
    for id in accepted.map(|call| &*call.id).chain(pending) {
        if !seen.insert(id.to_owned()) {
            return Err(StateError::Inconsistent);
        }
    }
    Ok(seen)
}

impl fmt::Debug for Transcript {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Transcript")
            .field("entries", &self.entries)
            .field("changes", &self.changes.len())
            .finish_non_exhaustive()
    }
}
