//! A store in memory, for tests and prototypes. It can also play out a hard
//! reset, which a real one only meets when the power goes.

use {
    super::{
        Changes, Checkpoint, Commit, CommitError, Committed, Content, Continuity, Conversation,
        ConversationId, Decision, Effect, EffectId, Entry, Generation, Head, JournalEntry, Kept,
        MAX_JOURNAL_BYTES, MAX_JOURNAL_ENTRIES, OpenError, Payload, Receipt, ResetGeneration, Run,
        RunId, Session, SessionScope, SessionStatus, Store, StoreReader, StoreWriter, Submission,
        SubmissionId, Target, TaskId, VerifiedReader, View, decide,
    },
    moonkit_time::UnixMillis,
    serde::Serialize,
    std::{
        collections::{BTreeMap, BTreeSet},
        convert::Infallible,
        io::{self, Read},
        ops::Bound,
        sync::{Arc, Mutex, MutexGuard, PoisonError},
    },
};

/// Keeps sessions for as long as it or one of its handles lives. Clones
/// share them, as two processes share a database.
#[derive(Clone, Debug, Default)]
pub struct MemoryStore {
    sessions: Arc<Mutex<BTreeMap<SessionScope, Shared>>>,
}

type Shared = Arc<Mutex<Saved>>;

#[derive(Debug)]
struct Saved {
    records: Records,
    /// Synced apart from the records, so a reset does not take it back.
    /// Cleared only by an orderly exit.
    journal: BTreeMap<EffectId, JournalEntry>,
    /// The reset generation synced apart from the records.
    marker: ResetGeneration,
    loss: Loss,
    /// The writer holding the session's lock.
    owner: Option<Generation>,
    written: u64,
}

/// What the last reset did that no writer has recorded yet.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Loss {
    None,
    Commits,
    Database,
}

type SubmissionKey = (ConversationId, SubmissionId);

#[derive(Clone, Debug)]
struct Records {
    session: Session,
    conversations: BTreeMap<ConversationId, Conversation>,
    submissions: BTreeMap<SubmissionKey, Submission>,
    receipts: BTreeMap<SubmissionKey, Receipt>,
    runs: BTreeMap<RunId, Run>,
    checkpoints: BTreeMap<RunId, Checkpoint>,
    kept: BTreeMap<RunId, BTreeMap<TaskId, Kept>>,
    entries: BTreeMap<(ConversationId, Head), Entry>,
    /// Only the open ones, which every commit reads.
    effects: BTreeMap<EffectId, Effect>,
    /// The others, which the journal may still list.
    settled: BTreeSet<EffectId>,
    evidence: BTreeMap<EffectId, Payload>,
    contents: BTreeMap<Content, Arc<[u8]>>,
}

/// A session's records at one moment, for a later
/// [`hard_reset`](MemoryStore::hard_reset) to fall back to.
#[derive(Clone, Debug)]
pub struct SavePoint(Records);

fn lock<T>(shared: &Mutex<T>) -> MutexGuard<'_, T> {
    shared.lock().unwrap_or_else(PoisonError::into_inner)
}

impl MemoryStore {
    fn find(&self, scope: &SessionScope) -> Option<Shared> {
        lock(&self.sessions).get(scope).cloned()
    }

    /// What a hard reset could take a session back to. `None` if there is no
    /// such session.
    #[must_use]
    pub fn save_point(&self, scope: &SessionScope) -> Option<SavePoint> {
        let shared = self.find(scope)?;
        let saved = lock(&shared);
        Some(SavePoint(saved.records.clone()))
    }

    /// How many bytes the commits of a session wrote so far: every record in
    /// JSON, with its payload as it is where it is kept apart. A real store
    /// adds its own pages and indexes to that, but grows the same way.
    /// `None` if there is no such session.
    #[must_use]
    pub fn bytes_written(&self, scope: &SessionScope) -> Option<u64> {
        Some(lock(&*self.find(scope)?).written)
    }

    /// Loses every commit since `to`, as a power cut can, along with the
    /// writer. The action journal and the marker stay. Does nothing if there
    /// is no such session.
    pub fn hard_reset(&self, scope: &SessionScope, to: SavePoint) {
        self.lose(scope, Loss::Commits, |saved| saved.records = to.0);
    }

    /// Loses a session's records and journal, and leaves its marker and its
    /// content. Does nothing if there is no such session.
    pub fn lose_database(&self, scope: &SessionScope) {
        self.lose(scope, Loss::Database, |saved| {
            let contents = std::mem::take(&mut saved.records.contents);
            saved.records = Records {
                contents,
                ..Records::new(saved.records.session)
            };
            saved.journal.clear();
        });
    }

    fn lose(&self, scope: &SessionScope, loss: Loss, change: impl FnOnce(&mut Saved)) {
        let Some(shared) = self.find(scope) else {
            return;
        };
        let mut saved = lock(&shared);
        change(&mut saved);
        saved.loss = loss;
        saved.owner = None;
    }
}

impl Store for MemoryStore {
    type Error = Infallible;
    type Reader = MemoryReader;
    type Writer = MemoryWriter;

    fn create(&self, scope: &SessionScope) -> Result<MemoryWriter, OpenError<Infallible>> {
        let mut sessions = lock(&self.sessions);
        if sessions.contains_key(scope) {
            return Err(OpenError::Exists);
        }
        let session = Session::created();
        let owner = session.generation;
        let shared = Arc::new(Mutex::new(Saved {
            records: Records::new(session),
            journal: BTreeMap::new(),
            marker: owner.reset(),
            loss: Loss::None,
            owner: Some(owner),
            written: 0,
        }));
        sessions.insert(scope.clone(), shared.clone());
        Ok(MemoryWriter {
            reader: MemoryReader {
                shared,
                at: UnixMillis::default(),
            },
            owner,
        })
    }

    fn open(
        &self,
        scope: &SessionScope,
        at: UnixMillis,
    ) -> Result<MemoryWriter, OpenError<Infallible>> {
        let shared = self.find(scope).ok_or(OpenError::Unknown)?;
        let mut saved = lock(&shared);
        if saved.owner.is_some() {
            return Err(OpenError::Busy);
        }
        let session = match saved.loss {
            Loss::None | Loss::Commits => saved.records.session.reopened(saved.continuity(), at)?,
            Loss::Database => Session::rebuilt(Some(saved.marker), at)?,
        };
        if saved.loss == Loss::Commits {
            saved.restore_journal(at);
        }
        if session.status == SessionStatus::Open {
            saved.records.remove_unnamed_content();
        }
        let owner = session.generation;
        saved.records.session = session;
        saved.marker = owner.reset();
        saved.loss = Loss::None;
        saved.owner = Some(owner);
        drop(saved);
        Ok(MemoryWriter {
            reader: MemoryReader {
                shared,
                at: UnixMillis::default(),
            },
            owner,
        })
    }

    fn view(
        &self,
        scope: &SessionScope,
        at: UnixMillis,
    ) -> Result<MemoryReader, OpenError<Infallible>> {
        let shared = self.find(scope).ok_or(OpenError::Unknown)?;
        if lock(&shared).loss == Loss::Database {
            return Err(OpenError::Lost);
        }
        Ok(MemoryReader { shared, at })
    }
}

impl Saved {
    fn continuity(&self) -> Continuity {
        match self.loss {
            Loss::None => Continuity::Intact,
            Loss::Commits | Loss::Database => Continuity::MayHaveLostCommits {
                marker: Some(self.marker),
            },
        }
    }

    /// Whether the journal can take what `changes` adds to it.
    fn has_room(&self, changes: &Changes) -> bool {
        let open = &self.records.effects;
        let after = changes.effects.iter().filter(|e| e.needs_journal());
        if after.clone().all(|e| open.contains_key(&e.id)) {
            return true;
        }
        let same = open.values().filter(|e| e.needs_journal());
        let same = same.filter(|e| changes.effects.iter().all(|new| new.id != e.id));
        let (entries, bytes) = same.chain(after).fold((0, 0), |(entries, bytes), e| {
            (entries + 1, bytes + JournalEntry::from(e).bytes())
        });
        entries <= MAX_JOURNAL_ENTRIES && bytes <= MAX_JOURNAL_BYTES
    }

    fn restore_journal(&mut self, at: UnixMillis) {
        let Records {
            effects, settled, ..
        } = &mut self.records;
        for (id, entry) in &self.journal {
            if settled.contains(id) {
                continue;
            }
            effects
                .entry(id.clone())
                .or_insert_with(|| entry.clone().into_uncertain(at));
        }
    }

    fn write(&mut self, changes: Changes) {
        let synced = changes.effects.iter().filter(|e| e.needs_journal());
        let synced = synced.map(|e| (e.id.clone(), JournalEntry::from(e)));
        self.journal.extend(synced);
        self.written += size(&changes);
        self.records.write(changes);
    }
}

/// What a store has to write for `changes`.
fn size(changes: &Changes) -> u64 {
    let Changes {
        purge: _,
        forget: _,
        session,
        conversation,
        submission,
        receipt,
        run,
        checkpoint,
        kept,
        entries,
        effects,
        evidence,
    } = changes;
    let mut bytes = json(session) + json(effects);
    bytes += conversation.as_ref().map_or(0, json);
    bytes += submission.as_ref().map_or(0, json);
    bytes += receipt.as_ref().map_or(0, json);
    bytes += run.as_ref().map_or(0, json);
    let checkpoint = checkpoint.as_ref();
    bytes += checkpoint.map_or(0, |c| json(&c.header) + c.state.bytes.len());
    bytes += evidence.as_ref().map_or(0, |e| e.payload.bytes.len());
    let kept = kept.iter();
    bytes += kept
        .map(|k| json(&k.header) + k.payload.bytes.len())
        .sum::<usize>();
    let entries = entries.iter();
    bytes += entries
        .map(|e| json(&e.header) + e.history.bytes.len())
        .sum::<usize>();
    bytes as u64
}

fn json(record: &impl Serialize) -> usize {
    serde_json::to_vec(record).map_or(0, |bytes| bytes.len())
}

impl Records {
    fn new(session: Session) -> Self {
        Self {
            session,
            conversations: BTreeMap::new(),
            submissions: BTreeMap::new(),
            receipts: BTreeMap::new(),
            runs: BTreeMap::new(),
            checkpoints: BTreeMap::new(),
            kept: BTreeMap::new(),
            entries: BTreeMap::new(),
            effects: BTreeMap::new(),
            settled: BTreeSet::new(),
            evidence: BTreeMap::new(),
            contents: BTreeMap::new(),
        }
    }

    fn remove_unnamed_content(&mut self) {
        let named = self.submissions.values().flat_map(Submission::contents);
        let named = named.collect::<BTreeSet<_>>();
        self.contents.retain(|content, _| named.contains(content));
    }

    fn load(&self, target: &Target) -> View {
        let mut missing = Vec::new();
        let evidence = match target {
            Target::Effect { effect, .. } => self.evidence.get(effect),
            Target::Session
            | Target::Conversation(_)
            | Target::Submission { .. }
            | Target::Run(_) => None,
        };
        let (conversation, submission, run) = match target {
            Target::Session => (None, None, None),
            Target::Conversation(id) => (Some(id), None, None),
            Target::Submission {
                conversation,
                submission,
                run,
                contents,
            } => {
                missing.extend(contents.iter().filter(|c| !self.contents.contains_key(*c)));
                let run = run.as_ref().and_then(|id| self.runs.get(id));
                (Some(conversation), Some(submission), run)
            },
            Target::Run(id) | Target::Effect { run: id, .. } => {
                let run = self.runs.get(id);
                (
                    run.map(|run| &run.conversation),
                    run.map(|run| &run.submission),
                    run,
                )
            },
        };
        let receipt = conversation.zip(submission);
        let receipt = receipt.and_then(|(c, s)| self.receipts.get(&(c.clone(), s.clone())));
        View {
            missing,
            evidence: evidence.cloned(),
            session: self.session,
            conversation: conversation
                .and_then(|id| self.conversations.get(id))
                .cloned(),
            receipt: receipt.cloned(),
            run: run.cloned(),
            effects: self.effects.values().cloned().collect(),
        }
    }

    fn purge(&mut self, id: &ConversationId) {
        let Self {
            session: _,
            conversations: _,
            submissions,
            receipts,
            runs,
            checkpoints,
            kept,
            entries,
            // They still have to be reviewed.
            effects: _,
            settled: _,
            evidence: _,
            // The next open removes what nothing names any more.
            contents: _,
        } = self;
        submissions.retain(|(conversation, _), _| conversation != id);
        receipts.retain(|(conversation, _), _| conversation != id);
        entries.retain(|(conversation, _), _| conversation != id);
        runs.retain(|_, run| run.conversation != *id);
        checkpoints.retain(|run, _| runs.contains_key(run));
        kept.retain(|run, _| runs.contains_key(run));
    }

    fn write(&mut self, changes: Changes) {
        let Changes {
            purge,
            forget,
            session,
            conversation,
            submission,
            receipt,
            run,
            checkpoint,
            kept,
            entries,
            effects,
            evidence,
        } = changes;
        if let Some(id) = purge {
            self.purge(&id);
        }
        if let Some(id) = forget {
            self.kept.remove(&id);
        }
        self.session = session;
        self.conversations
            .extend(conversation.map(|c| (c.id.clone(), c)));
        self.submissions
            .extend(submission.map(|s| ((s.conversation().clone(), s.id().clone()), s)));
        self.receipts
            .extend(receipt.map(|r| ((r.conversation.clone(), r.submission.clone()), r)));
        self.runs.extend(run.map(|r| (r.id.clone(), r)));
        self.checkpoints
            .extend(checkpoint.map(|c| (c.header.run.clone(), c)));
        for kept in kept {
            let of_run = self.kept.entry(kept.header.run.clone()).or_default();
            of_run.insert(kept.header.task.clone(), kept);
        }
        let entries = entries.into_iter();
        self.entries
            .extend(entries.map(|e| ((e.header.conversation.clone(), e.header.head), e)));
        self.evidence
            .extend(evidence.map(|e| (e.effect, e.payload)));
        for effect in effects {
            if effect.is_open() {
                self.effects.insert(effect.id.clone(), effect);
                continue;
            }
            self.effects.remove(&effect.id);
            self.evidence.remove(&effect.id);
            self.settled.insert(effect.id);
        }
    }
}

/// A look at a session in a [`MemoryStore`].
#[derive(Clone, Debug)]
pub struct MemoryReader {
    shared: Shared,
    /// When this look began, for a loss no writer has recorded.
    at: UnixMillis,
}

impl StoreReader for MemoryReader {
    type Error = Infallible;

    fn load(&self, target: &Target) -> Result<View, Infallible> {
        let saved = lock(&self.shared);
        let view = saved.records.load(target);
        let session = view.session.viewed(saved.continuity(), self.at);
        Ok(View { session, ..view })
    }

    fn conversations(&self) -> Result<Vec<Conversation>, Infallible> {
        let saved = lock(&self.shared);
        Ok(saved.records.conversations.values().cloned().collect())
    }

    fn checkpoint(&self, run: &RunId) -> Result<Option<Checkpoint>, Infallible> {
        Ok(lock(&self.shared).records.checkpoints.get(run).cloned())
    }

    fn kept(&self, run: &RunId) -> Result<Vec<Kept>, Infallible> {
        let saved = lock(&self.shared);
        let kept = saved.records.kept.get(run);
        Ok(kept
            .into_iter()
            .flat_map(BTreeMap::values)
            .cloned()
            .collect())
    }

    fn evidence(&self, effect: &EffectId) -> Result<Option<Payload>, Infallible> {
        Ok(lock(&self.shared).records.evidence.get(effect).cloned())
    }

    fn submission(
        &self,
        conversation: &ConversationId,
        submission: &SubmissionId,
    ) -> Result<Option<Submission>, Infallible> {
        let key = (conversation.clone(), submission.clone());
        Ok(lock(&self.shared).records.submissions.get(&key).cloned())
    }

    fn entries(
        &self,
        conversation: &ConversationId,
        after: Head,
        limit: usize,
    ) -> Result<Vec<Entry>, Infallible> {
        let saved = lock(&self.shared);
        let after = Bound::Excluded((conversation.clone(), after));
        let later = saved.records.entries.range((after, Bound::Unbounded));
        let later = later.take_while(|((of, _), _)| of == conversation);
        Ok(later.take(limit).map(|(_, entry)| entry.clone()).collect())
    }

    fn content(&self, content: Content) -> Result<Option<Box<dyn Read + Send>>, Infallible> {
        let bytes = lock(&self.shared).records.contents.get(&content).cloned();
        Ok(bytes.map(|bytes| {
            let reader = VerifiedReader::new(io::Cursor::new(bytes), content);
            Box::new(reader) as Box<dyn Read + Send>
        }))
    }
}

/// The writer of a session in a [`MemoryStore`].
#[derive(Debug)]
pub struct MemoryWriter {
    reader: MemoryReader,
    owner: Generation,
}

impl StoreReader for MemoryWriter {
    type Error = Infallible;

    fn load(&self, target: &Target) -> Result<View, Infallible> {
        self.reader.load(target)
    }

    fn conversations(&self) -> Result<Vec<Conversation>, Infallible> {
        self.reader.conversations()
    }

    fn checkpoint(&self, run: &RunId) -> Result<Option<Checkpoint>, Infallible> {
        self.reader.checkpoint(run)
    }

    fn kept(&self, run: &RunId) -> Result<Vec<Kept>, Infallible> {
        self.reader.kept(run)
    }

    fn evidence(&self, effect: &EffectId) -> Result<Option<Payload>, Infallible> {
        self.reader.evidence(effect)
    }

    fn submission(
        &self,
        conversation: &ConversationId,
        submission: &SubmissionId,
    ) -> Result<Option<Submission>, Infallible> {
        self.reader.submission(conversation, submission)
    }

    fn entries(
        &self,
        conversation: &ConversationId,
        after: Head,
        limit: usize,
    ) -> Result<Vec<Entry>, Infallible> {
        self.reader.entries(conversation, after, limit)
    }

    fn content(&self, content: Content) -> Result<Option<Box<dyn Read + Send>>, Infallible> {
        self.reader.content(content)
    }
}

impl StoreWriter for MemoryWriter {
    type Staged = Vec<u8>;

    fn stage(&mut self) -> Result<Vec<u8>, Infallible> {
        Ok(Vec::new())
    }

    fn keep(&mut self, staged: Vec<u8>) -> Result<Content, Infallible> {
        let content = Content::of(&staged);
        let contents = &mut lock(&self.reader.shared).records.contents;
        contents.insert(content, staged.into());
        Ok(content)
    }

    fn commit(&mut self, commit: Commit) -> Result<Committed, CommitError<Infallible>> {
        let mut saved = lock(&self.reader.shared);
        let view = saved.records.load(&commit.transition.target());
        let Decision { reply, changes } = decide(view, commit)?;
        if let Some(changes) = changes {
            if !saved.has_room(&changes) {
                return Err(CommitError::JournalFull);
            }
            saved.write(*changes);
        }
        Ok(Committed {
            sequence: saved.records.session.commits,
            reply,
        })
    }

    fn close(self) -> Result<(), Infallible> {
        let mut saved = lock(&self.reader.shared);
        if saved.owner == Some(self.owner) {
            let Saved {
                records, journal, ..
            } = &mut *saved;
            journal.retain(|id, _| records.effects.contains_key(id));
        }
        Ok(())
    }
}

impl Drop for MemoryWriter {
    fn drop(&mut self) {
        let mut saved = lock(&self.reader.shared);
        // After a reset the session may already belong to someone else.
        if saved.owner == Some(self.owner) {
            saved.owner = None;
        }
    }
}
