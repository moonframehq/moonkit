//! A store that stops right after a commit, until the proof lets it go on. So
//! what a worker does between a commit and its return is not left to chance.

use {
    super::DriverFixture,
    crate::durable::{
        Checkpoint, Commit, CommitError, Committed, Content, Conversation, ConversationId,
        EffectId, Entry, Head, Kept, OpenError, Payload, RunId, SessionScope, Sessions, Store,
        StoreReader, StoreWriter, Submission, SubmissionId, Target, Transition, UnixMillis, View,
        conformance::Fixture,
    },
    std::{
        io::Read,
        sync::{Arc, Mutex, PoisonError, mpsc},
    },
    tokio::sync::oneshot,
};

struct Barrier {
    after: Box<dyn Fn(&Transition) -> bool + Send>,
    reached: oneshot::Sender<()>,
    released: mpsc::Receiver<()>,
}

/// Dropping it lets the store go on.
pub(super) struct Pause {
    /// The commit is written, and nobody has heard of it.
    pub reached: oneshot::Receiver<()>,
    _release: mpsc::Sender<()>,
}

type Next = Arc<Mutex<Option<Barrier>>>;

pub(super) struct Pausing<F: Fixture> {
    inner: F,
    sessions: Sessions<PausingStore<F::Store>>,
    next: Next,
}

impl<F: DriverFixture> Pausing<F> {
    pub fn new(inner: F) -> Self {
        let next = Next::default();
        let store = PausingStore {
            inner: inner.sessions().0,
            next: next.clone(),
        };
        Self {
            inner,
            sessions: Sessions::new(store),
            next,
        }
    }

    /// Stops once after the next commit that `after` picks.
    pub fn pause(&self, after: impl Fn(&Transition) -> bool + Send + 'static) -> Pause {
        let (send, reached) = oneshot::channel();
        let (release, released) = mpsc::channel();
        let barrier = Barrier {
            after: Box::new(after),
            reached: send,
            released,
        };
        *self.next.lock().unwrap_or_else(PoisonError::into_inner) = Some(barrier);
        Pause {
            reached,
            _release: release,
        }
    }
}

impl<F: Fixture> Fixture for Pausing<F> {
    type Mark = F::Mark;
    type Store = PausingStore<F::Store>;

    fn store(&self) -> &Self::Store {
        &self.sessions.0
    }

    fn mark(&self, scope: &SessionScope) -> Self::Mark {
        self.inner.mark(scope)
    }

    fn hard_reset(&self, scope: &SessionScope, mark: Self::Mark) {
        self.inner.hard_reset(scope, mark);
    }

    fn lose_database(&self, scope: &SessionScope) {
        self.inner.lose_database(scope);
    }
}

impl<F: DriverFixture> DriverFixture for Pausing<F> {
    fn sessions(&self) -> Sessions<Self::Store> {
        self.sessions.clone()
    }
}

pub(super) struct PausingStore<S> {
    inner: Arc<S>,
    next: Next,
}

impl<S: Store> PausingStore<S> {
    fn writer(&self, inner: S::Writer) -> PausingWriter<S::Writer> {
        PausingWriter {
            inner,
            next: self.next.clone(),
        }
    }
}

impl<S: Store> Store for PausingStore<S> {
    type Error = S::Error;
    type Reader = S::Reader;
    type Writer = PausingWriter<S::Writer>;

    fn create(&self, scope: &SessionScope) -> Result<Self::Writer, OpenError<S::Error>> {
        Ok(self.writer(self.inner.create(scope)?))
    }

    fn open(
        &self,
        scope: &SessionScope,
        at: UnixMillis,
    ) -> Result<Self::Writer, OpenError<S::Error>> {
        Ok(self.writer(self.inner.open(scope, at)?))
    }

    fn view(&self, scope: &SessionScope, at: UnixMillis) -> Result<S::Reader, OpenError<S::Error>> {
        self.inner.view(scope, at)
    }
}

pub(super) struct PausingWriter<W> {
    inner: W,
    next: Next,
}

impl<W: StoreWriter> StoreReader for PausingWriter<W> {
    type Error = W::Error;

    fn load(&self, target: &Target) -> Result<View, W::Error> {
        self.inner.load(target)
    }

    fn conversations(&self) -> Result<Vec<Conversation>, W::Error> {
        self.inner.conversations()
    }

    fn checkpoint(&self, run: &RunId) -> Result<Option<Checkpoint>, W::Error> {
        self.inner.checkpoint(run)
    }

    fn kept(&self, run: &RunId) -> Result<Vec<Kept>, W::Error> {
        self.inner.kept(run)
    }

    fn evidence(&self, effect: &EffectId) -> Result<Option<Payload>, W::Error> {
        self.inner.evidence(effect)
    }

    fn submission(
        &self,
        conversation: &ConversationId,
        submission: &SubmissionId,
    ) -> Result<Option<Submission>, W::Error> {
        self.inner.submission(conversation, submission)
    }

    fn entries(
        &self,
        conversation: &ConversationId,
        after: Head,
        limit: usize,
    ) -> Result<Vec<Entry>, W::Error> {
        self.inner.entries(conversation, after, limit)
    }

    fn content(&self, content: Content) -> Result<Option<Box<dyn Read + Send>>, W::Error> {
        self.inner.content(content)
    }
}

impl<W: StoreWriter> StoreWriter for PausingWriter<W> {
    type Staged = W::Staged;

    fn stage(&mut self) -> Result<W::Staged, W::Error> {
        self.inner.stage()
    }

    fn keep(&mut self, staged: W::Staged) -> Result<Content, W::Error> {
        self.inner.keep(staged)
    }

    fn commit(&mut self, commit: Commit) -> Result<Committed, CommitError<W::Error>> {
        let barrier = {
            let mut next = self.next.lock().unwrap_or_else(PoisonError::into_inner);
            next.take_if(|barrier| (barrier.after)(&commit.transition))
        };
        let committed = self.inner.commit(commit);
        if let Some(barrier) = barrier {
            // Both fail only when the proof is over.
            let _ = barrier.reached.send(());
            let _ = barrier.released.recv();
        }
        committed
    }

    fn close(self) -> Result<(), W::Error> {
        self.inner.close()
    }
}
