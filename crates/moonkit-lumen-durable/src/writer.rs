use {
    crate::{
        BootId, Error, Result,
        content::{self, StagedContent, Unnamed},
        database,
        disk::{Disk, Step},
        files::{self, Files, Lock},
        marker::{Found, Marker, State},
        records,
        reset::{Contents, Past, classify},
    },
    moonkit_lumen::durable::{
        Changes, Checkpoint, Commit, CommitError, Committed, Content, Continuity, Conversation,
        ConversationId, Decision, Effect, EffectId, Entry, Head, JournalEntry, Kept,
        MAX_JOURNAL_BYTES, MAX_JOURNAL_ENTRIES, OpenError, Payload, Replay, ResetGeneration, RunId,
        Session, SessionScope, SessionStatus, StoreReader, StoreWriter, Submission, SubmissionId,
        Target, UnixMillis, View, decide,
    },
    moonkit_sqlite::{CheckpointMode, checkpoint, checkpoint_truncate_nowait},
    rusqlite::{Connection, Transaction, TransactionBehavior},
    std::{
        collections::{BTreeMap, BTreeSet},
        io::Read,
        path::{Path, PathBuf},
    },
};

/// How far the log grows before its contents move into the database.
const LOG_GROWTH: u64 = 4 * 1024 * 1024;

/// The one handle that can change a session. Every call blocks.
///
/// Dropping it is safe but counts as a crash: the marker stays `open`, so a
/// restart of the machine holds the session. Use
/// [`close`](StoreWriter::close).
///
/// After a failed commit or sync, what reached the disk is unknown. Each later
/// change then fails with [`Error::WriterFailed`].
pub struct SqliteWriter {
    connection: Connection,
    files: Files,
    disk: Disk,
    boot: Option<BootId>,
    reset: ResetGeneration,
    failed: bool,
    /// Settled actions whose outcome may not be on the disk yet.
    unsynced: Vec<EffectId>,
    /// Settled actions that the next journaled commit removes.
    removable: Vec<EffectId>,
    /// Content files that may not be on the disk yet.
    unsynced_content: BTreeSet<PathBuf>,
    /// The log's length at which to try the next checkpoint.
    checkpoint_at: u64,
    // Last, so that it is released after the connection closes.
    _lock: Lock,
}

/// What the first commit of a writer records.
struct Start {
    session: Session,
    /// Whether the session has no records yet.
    afresh: bool,
    /// When a loss was found, if one was.
    loss: Option<UnixMillis>,
}

/// What is there before a writer touches it, under its lock.
struct Previous {
    lock: Lock,
    found: Found,
    /// `None` if there is no database to read.
    connection: Option<Connection>,
    contents: Contents,
}

impl Previous {
    fn read(files: &Files, scope: &SessionScope) -> Result<Self> {
        let lock = Lock::acquire(&files.lock)?;
        database::refuse_unsupported(files)?;
        let found = Found::read(files)?;
        let (connection, contents) = match database::without_records(files)? {
            Some(contents) => (None, contents),
            None => {
                let connection = database::open_writable(files)?;
                let contents = database::contents(&connection, files)?;
                (Some(connection), contents)
            },
        };
        if let (Some(connection), Contents::Session(_)) = (&connection, contents)
            && !records::has_scope(connection, scope)?
        {
            return Err(Error::WrongScope {
                path: files.database.clone(),
            });
        }
        Ok(Self {
            lock,
            found,
            connection,
            contents,
        })
    }

    fn session(&self) -> Result<Session> {
        records::session(self.connection.as_ref().ok_or(Error::SessionMissing)?)
    }

    fn classify(&self, boot: Option<&BootId>) -> Past {
        classify(self.contents, &self.found, boot)
    }
}

impl SqliteWriter {
    pub(crate) fn create(
        path: &Path,
        scope: &SessionScope,
        boot: Option<&BootId>,
        mut disk: Disk,
    ) -> Result<Self, OpenError<Error>> {
        let files = Files::prepare(path, &mut disk)?;
        let previous = match Previous::read(&files, scope) {
            Ok(previous) => previous,
            // Whoever has it open creates the marker before any record.
            Err(Error::WriterActive { .. }) if files::length(&files.marker)?.is_some() => {
                return Err(OpenError::Exists);
            },
            Err(Error::WriterActive { .. }) => return Err(OpenError::Busy),
            Err(error) => return Err(error.into()),
        };
        match previous.classify(boot) {
            Past::New => {},
            Past::Lost { .. } | Past::Session(_) => return Err(OpenError::Exists),
        }
        let start = Start {
            session: Session::created(),
            afresh: true,
            loss: None,
        };
        Ok(Self::start(files, previous, scope, boot, disk, start)?)
    }

    pub(crate) fn open(
        path: &Path,
        scope: &SessionScope,
        boot: Option<&BootId>,
        at: UnixMillis,
        disk: Disk,
    ) -> Result<Self, OpenError<Error>> {
        let Some(files) = Files::existing(path)? else {
            return Err(OpenError::Unknown);
        };
        let previous = match Previous::read(&files, scope) {
            Ok(previous) => previous,
            Err(Error::WriterActive { .. }) => return Err(OpenError::Busy),
            Err(error) => return Err(error.into()),
        };
        let start = match previous.classify(boot) {
            Past::New => return Err(OpenError::Unknown),
            Past::Lost { marker } => Start {
                session: Session::rebuilt(marker, at)?,
                afresh: true,
                loss: Some(at),
            },
            Past::Session(continuity) => Start {
                session: previous.session()?.reopened(continuity, at)?,
                afresh: false,
                loss: match continuity {
                    Continuity::Intact => None,
                    Continuity::MayHaveLostCommits { .. } => Some(at),
                },
            },
        };
        Ok(Self::start(files, previous, scope, boot, disk, start)?)
    }

    fn start(
        files: Files,
        previous: Previous,
        scope: &SessionScope,
        boot: Option<&BootId>,
        mut disk: Disk,
        start: Start,
    ) -> Result<Self> {
        let Previous {
            lock,
            found,
            connection,
            contents,
        } = previous;
        let Start {
            session,
            afresh,
            loss,
        } = start;
        let new_log = files::length(&files.log)?.is_none();
        if let (Contents::Absent, Found::Marker(marker)) = (contents, &found) {
            // An empty file beside a marker from this boot looks like a new
            // session. Before making one, leave a marker that holds by itself.
            Marker {
                state: State::Open,
                boot: None,
                generation: marker.generation,
            }
            .replace(&files, &mut disk)?;
        }
        if files::length(&files.database)?.is_none() {
            disk.run(Step::CreateDatabase, || {
                files::create(&files.database).map(drop)
            })?;
        }
        let connection = match connection {
            Some(connection) => connection,
            None => database::open_writable(&files)?,
        };
        let mut writer = Self {
            connection,
            files,
            disk,
            boot: boot.cloned(),
            reset: session.generation.reset(),
            failed: false,
            unsynced: Vec::new(),
            removable: Vec::new(),
            unsynced_content: BTreeSet::new(),
            checkpoint_at: LOG_GROWTH,
            _lock: lock,
        };
        if loss.is_none() {
            writer.mark(State::Open)?;
        }
        database::configure(&writer.connection)?;
        writer.write(|tx, _| -> Result<()> {
            database::migrate(tx)?;
            if afresh {
                records::write_scope(tx, scope)?;
            }
            if let Some(since) = loss {
                for entry in records::unrecorded_actions(tx)? {
                    records::write_effect(tx, &entry.into_uncertain(since))?;
                }
            }
            records::write_session(tx, &session)
        })?;
        if loss.is_some() {
            // The loss must be on the disk before the old marker goes, so that
            // a crash in between finds that one and holds again.
            writer.sync_log()?;
            writer.sync_directory()?;
            writer.mark(State::Open)?;
        } else if new_log {
            writer.sync_directory()?;
        }
        writer.unsynced = records::settled_actions(&writer.connection)?;
        let named = records::named_contents(&writer.connection)?;
        let unnamed = match session.status {
            SessionStatus::Open => Unnamed::Remove,
            SessionStatus::Held { .. } => Unnamed::Keep,
        };
        let kept = content::clean_up(&writer.files.content, &named, unnamed)?;
        let synced = match &found {
            Found::Marker(marker) => marker.state == State::Clean && loss.is_none(),
            Found::Missing | Found::Unreadable => false,
        };
        if !synced {
            writer.unsynced_content = kept;
        }
        Ok(writer)
    }

    /// Commit one whole change, without a sync. One that returns an error is
    /// rolled back and leaves the writer usable.
    fn write<T, E: From<Error>>(
        &mut self,
        change: impl FnOnce(&Transaction<'_>, &Path) -> Result<T, E>,
    ) -> Result<T, E> {
        self.usable()?;
        let tx = self
            .connection
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(Error::from)?;
        let value = change(&tx, &self.files.content)?;
        self.disk.run(Step::Commit, || Ok(tx.commit()?))?;
        self.limit_log();
        Ok(value)
    }

    /// Keep the log from growing without bound. The commit before this stands
    /// whatever happens here, so a failure only stops the next one.
    fn limit_log(&mut self) {
        let length = || files::length(&self.files.log).map(|length| length.unwrap_or(0));
        let result = length().and_then(|now| {
            if now < self.checkpoint_at {
                return Ok(self.checkpoint_at);
            }
            checkpoint_truncate_nowait(&self.connection)?;
            // A viewer can keep the log in use. Try again after more growth.
            Ok(length()?.saturating_add(LOG_GROWTH))
        });
        match result {
            Ok(next) => self.checkpoint_at = next,
            Err(_) => self.failed = true,
        }
    }

    /// Put every commit so far on the disk.
    fn sync_log(&mut self) -> Result<()> {
        self.usable()?;
        self.disk.run(Step::LogSync, || self.files.sync_log())?;
        self.removable.append(&mut self.unsynced);
        Ok(())
    }

    fn sync_directory(&mut self) -> Result<()> {
        self.disk
            .run(Step::Directory, || self.files.sync_directory())
    }

    fn mark(&mut self, state: State) -> Result<()> {
        Marker {
            state,
            boot: self.boot.clone(),
            generation: self.reset,
        }
        .replace(&self.files, &mut self.disk)
    }

    const fn usable(&self) -> Result<()> {
        if self.failed {
            return Err(Error::WriterFailed);
        }
        Ok(())
    }

    fn try_commit(&mut self, commit: Commit) -> Result<Committed, CommitError<Error>> {
        let target = commit.transition.target();
        let removable = std::mem::take(&mut self.removable);
        let mut settled = Vec::new();
        let mut journaled = false;
        let written = self.write(|tx, contents| -> Result<_, CommitError<Error>> {
            let view = records::load(tx, &target, contents)?;
            let sequence = view.session.commits;
            let journal = open_actions(&view.effects);
            let Decision { reply, changes } = decide(view, commit)?;
            let Some(changes) = changes else {
                return Ok(Committed { sequence, reply });
            };
            journaled = adds_action(&journal, &changes)?;
            if journaled {
                records::remove_settled(tx, &removable)?;
            }
            records::write(tx, &changes)?;
            let closed = changes.effects.iter().filter(|effect| is_settled(effect));
            settled.extend(closed.map(|effect| effect.id.clone()));
            Ok(Committed {
                sequence: changes.session.commits,
                reply,
            })
        });
        if written.is_err() || !journaled {
            self.removable = removable;
        }
        let committed = written?;
        self.unsynced.extend(settled);
        if journaled {
            self.sync_log()?;
        }
        Ok(committed)
    }
}

/// What the journal holds of these open effects, and the bytes each takes.
fn open_actions(effects: &[Effect]) -> BTreeMap<EffectId, usize> {
    let journaled = effects.iter().filter(|effect| effect.needs_journal());
    journaled
        .map(|effect| (effect.id.clone(), JournalEntry::from(effect).bytes()))
        .collect()
}

/// Whether `changes` adds to the journal, which then must have room for it.
fn adds_action(
    open: &BTreeMap<EffectId, usize>,
    changes: &Changes,
) -> Result<bool, CommitError<Error>> {
    let mut after = open.clone();
    for effect in &changes.effects {
        after.remove(&effect.id);
    }
    after.extend(open_actions(&changes.effects));
    if after.keys().all(|id| open.contains_key(id)) {
        return Ok(false);
    }
    if after.len() > MAX_JOURNAL_ENTRIES || after.values().sum::<usize>() > MAX_JOURNAL_BYTES {
        return Err(CommitError::JournalFull);
    }
    Ok(true)
}

/// Whether the journal may still list an effect that is over.
fn is_settled(effect: &Effect) -> bool {
    !effect.is_open() && effect.replay == Replay::Never
}

impl StoreReader for SqliteWriter {
    type Error = Error;

    fn load(&self, target: &Target) -> Result<View> {
        // Nobody else can commit between these reads.
        records::load(&self.connection, target, &self.files.content)
    }

    fn conversations(&self) -> Result<Vec<Conversation>> {
        records::conversations(&self.connection)
    }

    fn checkpoint(&self, run: &RunId) -> Result<Option<Checkpoint>> {
        records::checkpoint(&self.connection, run)
    }

    fn kept(&self, run: &RunId) -> Result<Vec<Kept>> {
        records::kept(&self.connection, run)
    }

    fn evidence(&self, effect: &EffectId) -> Result<Option<Payload>> {
        records::evidence(&self.connection, effect)
    }

    fn submission(
        &self,
        conversation: &ConversationId,
        submission: &SubmissionId,
    ) -> Result<Option<Submission>> {
        records::submission(&self.connection, conversation, submission)
    }

    fn entries(
        &self,
        conversation: &ConversationId,
        after: Head,
        limit: usize,
    ) -> Result<Vec<Entry>> {
        records::entries(&self.connection, conversation, after, limit)
    }

    fn content(&self, content: Content) -> Result<Option<Box<dyn Read + Send>>> {
        content::read(&self.files.content, content)
    }
}

impl StoreWriter for SqliteWriter {
    type Staged = StagedContent;

    fn stage(&mut self) -> Result<StagedContent> {
        self.usable()?;
        StagedContent::create(&self.files.content)
    }

    fn keep(&mut self, staged: StagedContent) -> Result<Content> {
        self.usable()?;
        let directory = &self.files.content;
        let content = self
            .disk
            .run(Step::ContentRename, || staged.rename(directory))?;
        let stored = directory.join(content::name(content.sha256()));
        self.unsynced_content.insert(stored);
        Ok(content)
    }

    fn commit(&mut self, commit: Commit) -> Result<Committed, CommitError<Error>> {
        let committed = self.try_commit(commit);
        if let Err(CommitError::Storage(_)) = &committed {
            // Retrying a failed sync can succeed without writing what was
            // lost. Only a new writer sees what was committed.
            self.failed = true;
        }
        committed
    }

    /// End in order, so that a later restart of the machine holds nothing.
    ///
    /// If anything fails, or a viewer keeps the log in use for 5 seconds, the
    /// marker stays `open`.
    fn close(mut self) -> Result<()> {
        self.usable()?;
        self.disk.run(Step::ContentSync, || {
            content::sync(&self.files.content, &self.unsynced_content)
        })?;
        if !self.unsynced.is_empty() {
            self.sync_log()?;
        }
        if !self.removable.is_empty() {
            let removable = std::mem::take(&mut self.removable);
            self.write(|tx, _| records::remove_settled(tx, &removable))?;
        }
        self.usable()?;
        self.disk.run(Step::Checkpoint, || {
            // SQLite syncs the log, copies it, syncs the database and only then
            // truncates the log. Syncing the database ourselves would need a
            // descriptor, and closing it would drop the viewers' locks.
            let result = checkpoint(&self.connection, CheckpointMode::Truncate)?;
            let left = files::length(&self.files.log)?.unwrap_or(0);
            if result.busy != 0 || result.remaining() != Some(0) || left != 0 {
                return Err(Error::CheckpointIncomplete);
            }
            Ok(())
        })?;
        self.sync_directory()?;
        self.mark(State::Clean)
    }
}

#[cfg(test)]
impl SqliteWriter {
    /// Give up at once when a viewer is in the way.
    pub(crate) fn stop_waiting(&self) {
        self.connection
            .busy_timeout(std::time::Duration::ZERO)
            .unwrap();
    }

    /// What the journal lists, settled or not.
    pub(crate) fn journaled(&self) -> Vec<String> {
        let mut query = self
            .connection
            .prepare("SELECT effect FROM journal ORDER BY effect")
            .unwrap();
        let ids = query.query_map([], |row| row.get(0)).unwrap();
        ids.map(Result::unwrap).collect()
    }

    /// Call `look` with the records of `transition` written but not committed,
    /// then undo them.
    pub(crate) fn while_writing(
        &mut self,
        transition: &moonkit_lumen::durable::Transition,
        look: impl FnOnce(),
    ) {
        let undone = self.write(|tx, contents| -> Result<(), CommitError<Error>> {
            let view = records::load(tx, &transition.target(), contents)?;
            let commit = Commit {
                writer: view.session.generation,
                at: UnixMillis(1),
                transition: transition.clone(),
            };
            records::write(tx, &decide(view, commit)?.changes.unwrap())?;
            look();
            Err(CommitError::JournalFull)
        });
        assert!(matches!(undone, Err(CommitError::JournalFull)));
    }
}
