//! Async handles around a blocking store.
//!
//! They own the store's side, so nothing else can call it from a runtime
//! thread. Opening, reading, committing, closing and even dropping it all
//! happen on the runtime's blocking threads.

use {
    super::{
        Checkpoint, Commit, CommitError, Committed, Content, Conversation, ConversationId,
        EffectId, Entry, Generation, Head, Kept, OpenError, Payload, Rejection, RunId,
        SessionScope, Store, StoreReader, StoreWriter, Submission, SubmissionId, Target, View,
    },
    moonkit_time::UnixMillis,
    std::{
        collections::BTreeSet,
        fmt,
        io::{self, Read, Write},
        sync::{Arc, MutexGuard, PoisonError},
    },
    tokio::{
        runtime::Handle,
        sync::Mutex,
        task::{JoinError, spawn_blocking},
    },
};

#[derive(Debug, thiserror::Error)]
pub enum HandleError<E> {
    /// The transition was refused and nothing was written.
    #[error(transparent)]
    Rejected(#[from] Rejection),
    /// See [`CommitError::JournalFull`]. Nothing was written.
    #[error("Too many actions are waiting for an outcome or a review")]
    JournalFull,
    /// Content could not be read, was damaged, or could not be written where
    /// the caller wanted it. The handle stays open.
    #[error("Could not copy the content")]
    Content(#[source] io::Error),
    #[error(transparent)]
    Open(OpenError<E>),
    /// The store failed. If this was a commit, it may or may not have been
    /// written, and the writer is now closed. After any other call the handle
    /// stays open.
    #[error("The session store failed")]
    Storage(#[source] E),
    /// The store's thread died, which closes the handle too.
    #[error("The session store was interrupted")]
    Interrupted(#[from] JoinError),
    /// Closed, possibly by an earlier failure. Open the session again to see
    /// what was committed.
    #[error("The session is closed")]
    Closed,
}

type Result<T, E> = std::result::Result<T, HandleError<E>>;

/// Opens sessions of `S` from async code.
pub struct Sessions<S>(pub(super) Arc<S>);

impl<S> Clone for Sessions<S> {
    fn clone(&self) -> Self {
        Self(self.0.clone())
    }
}

impl<S> fmt::Debug for Sessions<S> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Sessions")
    }
}

impl<S: Store> Sessions<S> {
    pub fn new(store: S) -> Self {
        Self(Arc::new(store))
    }

    /// See [`Store::create`].
    pub async fn create(&self, scope: SessionScope) -> Result<WriteSession<S::Writer>, S::Error> {
        let store = self.0.clone();
        spawn_blocking(move || WriteSession::new(store.create(&scope))).await?
    }

    /// See [`Store::open`].
    pub async fn open(
        &self,
        scope: SessionScope,
        at: UnixMillis,
    ) -> Result<WriteSession<S::Writer>, S::Error> {
        let store = self.0.clone();
        spawn_blocking(move || WriteSession::new(store.open(&scope, at))).await?
    }

    /// See [`Store::view`].
    pub async fn view(
        &self,
        scope: SessionScope,
        at: UnixMillis,
    ) -> Result<ReadSession<S::Reader>, S::Error> {
        let store = self.0.clone();
        spawn_blocking(move || {
            let reader = store.view(&scope, at).map_err(HandleError::Open)?;
            Ok(ReadSession(Slot::new(reader)))
        })
        .await?
    }
}

/// The blocking side of a handle, empty once closed.
///
/// The lock is taken before the work is handed over and travels with it, so
/// calls run in the order they were made. A caller that stops waiting does
/// not undo one that has started.
struct Slot<T: Send + 'static>(Option<Arc<Mutex<Option<T>>>>);

impl<T: Send + 'static> Slot<T> {
    fn new(side: T) -> Self {
        Self(Some(Arc::new(Mutex::new(Some(side)))))
    }

    /// Runs `work`, which gives the side back unless it must not be used
    /// again. A panic loses it too.
    async fn run<R: Send + 'static, E>(
        &self,
        work: impl FnOnce(T) -> (Option<T>, R) + Send + 'static,
    ) -> Result<R, E> {
        let shared = self.0.clone().ok_or(HandleError::Closed)?;
        let mut guard = shared.lock_owned().await;
        let done = spawn_blocking(move || {
            let (side, result) = work(guard.take()?);
            *guard = side;
            Some(result)
        });
        done.await?.ok_or(HandleError::Closed)
    }

    async fn read<R: Send + 'static>(
        &self,
        read: impl FnOnce(&mut T) -> std::result::Result<R, T::Error> + Send + 'static,
    ) -> Result<R, T::Error>
    where
        T: StoreReader,
    {
        self.run(move |mut side| {
            let result = read(&mut side);
            (Some(side), result)
        })
        .await?
        .map_err(HandleError::Storage)
    }
}

impl<T: Send + 'static> Drop for Slot<T> {
    fn drop(&mut self) {
        // Closing a database writes to disk. Outside a runtime there is no
        // thread to protect, so it may happen here.
        if let (Some(shared), Ok(runtime)) = (self.0.take(), Handle::try_current()) {
            runtime.spawn_blocking(move || drop(shared));
        }
    }
}

/// Copies on a blocking thread and gives `to` back. The store's side is free
/// meanwhile, so a large attachment holds up no commit.
async fn copy<W: Write + Send + 'static, E>(
    mut from: impl Read + Send + 'static,
    mut to: W,
) -> Result<W, E> {
    let copied = spawn_blocking(move || {
        io::copy(&mut from, &mut to)?;
        to.flush()?;
        Ok(to)
    });
    copied.await?.map_err(HandleError::Content)
}

/// The reads both handles offer. See [`StoreReader`] for each.
macro_rules! reads {
    ($side:ident) => {
        pub async fn load(&self, target: Target) -> Result<View, $side::Error> {
            self.0.read(move |side| side.load(&target)).await
        }

        pub async fn conversations(&self) -> Result<Vec<Conversation>, $side::Error> {
            self.0.read(|side| side.conversations()).await
        }

        pub async fn checkpoint(&self, run: RunId) -> Result<Option<Checkpoint>, $side::Error> {
            self.0.read(move |side| side.checkpoint(&run)).await
        }

        pub async fn kept(&self, run: RunId) -> Result<Vec<Kept>, $side::Error> {
            self.0.read(move |side| side.kept(&run)).await
        }

        pub async fn evidence(&self, effect: EffectId) -> Result<Option<Payload>, $side::Error> {
            self.0.read(move |side| side.evidence(&effect)).await
        }

        pub async fn submission(
            &self,
            conversation: ConversationId,
            submission: SubmissionId,
        ) -> Result<Option<Submission>, $side::Error> {
            self.0
                .read(move |side| side.submission(&conversation, &submission))
                .await
        }

        pub async fn entries(
            &self,
            conversation: ConversationId,
            after: Head,
            limit: usize,
        ) -> Result<Vec<Entry>, $side::Error> {
            self.0
                .read(move |side| side.entries(&conversation, after, limit))
                .await
        }

        /// Copies stored content into `to` and gives it back, or `None` if it
        /// is not stored. Fails if the bytes are damaged, in which case what
        /// `to` received must not be used.
        pub async fn copy_content<T: Write + Send + 'static>(
            &self,
            content: Content,
            to: T,
        ) -> Result<Option<T>, $side::Error> {
            let found = self.0.read(move |side| side.content(content)).await?;
            let Some(from) = found else {
                return Ok(None);
            };
            copy(from, to).await.map(Some)
        }
    };
}

/// A look at a session. It cannot commit and takes no lock.
///
/// ```compile_fail,E0599
/// # use moonkit_lumen::durable::{Commit, MemoryReader, ReadSession};
/// async fn change(session: ReadSession<MemoryReader>, commit: Commit) {
///     let _ = session.commit(commit).await;
/// }
/// ```
pub struct ReadSession<R: StoreReader>(Slot<R>);

impl<R: StoreReader> ReadSession<R> {
    reads!(R);
}

/// The one writer of a session, holding its lock until closed or dropped.
pub struct WriteSession<W: StoreWriter>(Slot<W>, Generation, Driving);

/// The runs that are being driven. It belongs to the session, so that it
/// holds for every driver of it.
#[derive(Default)]
struct Driving(std::sync::Mutex<BTreeSet<RunId>>);

impl Driving {
    fn runs(&self) -> MutexGuard<'_, BTreeSet<RunId>> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// The right to drive one run, until dropped.
pub(super) struct Claim<'a> {
    driving: &'a Driving,
    run: RunId,
}

impl Drop for Claim<'_> {
    fn drop(&mut self) {
        self.driving.runs().remove(&self.run);
    }
}

impl<W: StoreWriter> WriteSession<W> {
    reads!(W);

    fn new(opened: std::result::Result<W, OpenError<W::Error>>) -> Result<Self, W::Error> {
        let writer = opened.map_err(HandleError::Open)?;
        let view = writer.load(&Target::Session);
        let generation = view.map_err(HandleError::Storage)?.session.generation;
        Ok(Self(Slot::new(writer), generation, Driving::default()))
    }

    /// `None` while another claim to this run is held.
    pub(super) fn claim(&self, run: &RunId) -> Option<Claim<'_>> {
        self.2.runs().insert(run.clone()).then(|| Claim {
            driving: &self.2,
            run: run.clone(),
        })
    }

    /// What this writer puts in its commits and approval challenges.
    #[must_use]
    pub fn generation(&self) -> Generation {
        self.1
    }

    /// Stores everything `from` yields and says what it is. Compare that with
    /// what the sender claimed before admitting a submission that names it.
    /// Commits go on while it is copied.
    pub async fn store_content(
        &self,
        from: impl Read + Send + 'static,
    ) -> Result<Content, W::Error> {
        let staged = self.0.read(W::stage).await?;
        let staged = copy(from, staged).await?;
        self.0.read(move |writer| writer.keep(staged)).await
    }

    /// Commits one transition. Commits are written in the order this was
    /// first polled. Once handed to the store one finishes even if the caller
    /// stops waiting, so a caller that gave up must read what happened.
    ///
    /// After any failure but [`HandleError::Rejected`] and
    /// [`HandleError::JournalFull`] the outcome is unknown, and the handle
    /// stays closed.
    pub async fn commit(&self, commit: Commit) -> Result<Committed, W::Error> {
        self.0
            .run(move |mut writer| match writer.commit(commit) {
                Err(CommitError::Storage(error)) => (None, Err(HandleError::Storage(error))),
                Err(CommitError::JournalFull) => (Some(writer), Err(HandleError::JournalFull)),
                Err(CommitError::Rejected(rejection)) => {
                    (Some(writer), Err(HandleError::Rejected(rejection)))
                },
                Ok(committed) => (Some(writer), Ok(committed)),
            })
            .await?
    }

    /// Gives the session up as a crash would, after the commits already
    /// made. Once this returns it can be opened again, which dropping the
    /// handle does not promise. Every later call fails with
    /// [`HandleError::Closed`].
    pub async fn abandon(&self) {
        // Closed already, by a failure that let go of the session too.
        let _: Result<(), W::Error> = self
            .0
            .run(|writer| {
                drop(writer);
                (None, ())
            })
            .await;
    }

    /// Orderly exit, after the commits already made. See
    /// [`StoreWriter::close`].
    pub async fn close(self) -> Result<(), W::Error> {
        self.0
            .run(|writer| (None, writer.close()))
            .await?
            .map_err(HandleError::Storage)
    }
}
