//! The async handles over a store whose thread the test controls.

use {
    crate::durable::{
        Checkpoint, Commit, CommitError, Committed, Content, Conversation, ConversationId,
        EffectId, Entry, HandleError, Head, Kept, MemoryReader, MemoryStore, MemoryWriter,
        OpenError, Payload, RunId, SessionScope, Sessions, Store, StoreReader, StoreWriter,
        Submission, SubmissionId, Target, Transition, UnixMillis, View, WriteSession,
    },
    std::{
        io::{self, Read},
        sync::{
            Arc, Mutex,
            mpsc::{Receiver, Sender, channel},
        },
        thread::{self, ThreadId},
    },
};

#[derive(Debug, thiserror::Error)]
#[error("disk")]
struct Disk;

enum Next {
    Commit,
    Fail,
    Panic,
}

/// A memory store that says when a commit starts, waits to be told how it
/// ends, and notes the threads it is used on.
struct Gated {
    inner: MemoryStore,
    gate: Arc<Mutex<Gate>>,
}

struct Gate {
    started: Sender<()>,
    next: Receiver<Next>,
    threads: Sender<ThreadId>,
}

struct GatedWriter {
    inner: MemoryWriter,
    gate: Arc<Mutex<Gate>>,
}

struct GatedReader(MemoryReader);

struct Test {
    store: MemoryStore,
    sessions: Sessions<Gated>,
    started: Receiver<()>,
    next: Sender<Next>,
    threads: Receiver<ThreadId>,
}

fn test() -> Test {
    let (started, on_started) = channel();
    let (next, on_next) = channel();
    let (threads, on_threads) = channel();
    let store = MemoryStore::default();
    let gate = Gate {
        started,
        next: on_next,
        threads,
    };
    let sessions = Sessions::new(Gated {
        inner: store.clone(),
        gate: Arc::new(Mutex::new(gate)),
    });
    Test {
        store,
        sessions,
        started: on_started,
        next,
        threads: on_threads,
    }
}

fn storage(error: OpenError<std::convert::Infallible>) -> OpenError<Disk> {
    match error {
        OpenError::Busy => OpenError::Busy,
        OpenError::Exists => OpenError::Exists,
        OpenError::Lost => OpenError::Lost,
        OpenError::Generations(error) => OpenError::Generations(error),
        OpenError::Unknown => OpenError::Unknown,
        OpenError::Storage(never) => match never {},
    }
}

impl Gated {
    fn writer(&self, inner: MemoryWriter) -> GatedWriter {
        GatedWriter {
            inner,
            gate: self.gate.clone(),
        }
    }
}

impl Store for Gated {
    type Error = Disk;
    type Reader = GatedReader;
    type Writer = GatedWriter;

    fn create(&self, scope: &SessionScope) -> Result<GatedWriter, OpenError<Disk>> {
        let writer = self.inner.create(scope).map_err(storage)?;
        Ok(self.writer(writer))
    }

    fn open(&self, scope: &SessionScope, at: UnixMillis) -> Result<GatedWriter, OpenError<Disk>> {
        let writer = self.inner.open(scope, at).map_err(storage)?;
        Ok(self.writer(writer))
    }

    fn view(&self, scope: &SessionScope, at: UnixMillis) -> Result<GatedReader, OpenError<Disk>> {
        self.inner.view(scope, at).map(GatedReader).map_err(storage)
    }
}

macro_rules! reader {
    ($name:ty, $inner:tt) => {
        impl StoreReader for $name {
            type Error = Disk;

            fn load(&self, target: &Target) -> Result<View, Disk> {
                self.$inner.load(target).map_err(|never| match never {})
            }

            fn conversations(&self) -> Result<Vec<Conversation>, Disk> {
                self.$inner.conversations().map_err(|never| match never {})
            }

            fn checkpoint(&self, run: &RunId) -> Result<Option<Checkpoint>, Disk> {
                self.$inner.checkpoint(run).map_err(|never| match never {})
            }

            fn kept(&self, run: &RunId) -> Result<Vec<Kept>, Disk> {
                self.$inner.kept(run).map_err(|never| match never {})
            }

            fn evidence(&self, effect: &EffectId) -> Result<Option<Payload>, Disk> {
                self.$inner.evidence(effect).map_err(|never| match never {})
            }

            fn submission(
                &self,
                conversation: &ConversationId,
                submission: &SubmissionId,
            ) -> Result<Option<Submission>, Disk> {
                let found = self.$inner.submission(conversation, submission);
                found.map_err(|never| match never {})
            }

            fn entries(
                &self,
                conversation: &ConversationId,
                after: Head,
                limit: usize,
            ) -> Result<Vec<Entry>, Disk> {
                let found = self.$inner.entries(conversation, after, limit);
                found.map_err(|never| match never {})
            }

            fn content(&self, content: Content) -> Result<Option<Box<dyn Read + Send>>, Disk> {
                self.$inner.content(content).map_err(|never| match never {})
            }
        }
    };
}
reader!(GatedReader, 0);
reader!(GatedWriter, inner);

impl StoreWriter for GatedWriter {
    type Staged = Vec<u8>;

    fn stage(&mut self) -> Result<Vec<u8>, Disk> {
        self.inner.stage().map_err(|never| match never {})
    }

    fn keep(&mut self, staged: Vec<u8>) -> Result<Content, Disk> {
        self.inner.keep(staged).map_err(|never| match never {})
    }

    fn commit(&mut self, commit: Commit) -> Result<Committed, CommitError<Disk>> {
        let gate = self.gate.lock().unwrap();
        gate.threads.send(thread::current().id()).unwrap();
        gate.started.send(()).unwrap();
        let next = gate.next.recv().unwrap();
        drop(gate);
        match next {
            Next::Commit => self.inner.commit(commit).map_err(|error| match error {
                CommitError::Rejected(rejection) => CommitError::Rejected(rejection),
                CommitError::JournalFull => CommitError::JournalFull,
                CommitError::Storage(never) => match never {},
            }),
            Next::Fail => Err(CommitError::Storage(Disk)),
            Next::Panic => panic!("the store's thread died"),
        }
    }

    fn close(self) -> Result<(), Disk> {
        Ok(())
    }
}

impl Drop for GatedWriter {
    fn drop(&mut self) {
        // The test may have stopped listening.
        let gate = self.gate.lock().unwrap();
        let _ = gate.threads.send(thread::current().id());
    }
}

fn scope() -> SessionScope {
    let root = std::env::temp_dir().canonicalize().unwrap();
    SessionScope::new("lumen", root, "session".parse().unwrap()).unwrap()
}

fn create(session: &WriteSession<GatedWriter>, name: &str) -> Commit {
    Commit {
        writer: session.generation(),
        at: UnixMillis(1),
        transition: Transition::CreateConversation {
            conversation: name.parse().unwrap(),
        },
    }
}

fn saved(test: &Test) -> Vec<String> {
    let view = test.store.view(&scope(), UnixMillis(1)).unwrap();
    let conversations = view.conversations().unwrap();
    conversations.into_iter().map(|c| c.id.into()).collect()
}

/// On a runtime with one thread, a commit stuck on the disk lets everything
/// else run.
#[tokio::test]
async fn disk_work_stays_off_the_runtime() {
    let test = test();
    let session = test.sessions.create(scope()).await.unwrap();
    let commit = session.commit(create(&session, "a"));
    let meanwhile = async {
        while test.started.try_recv().is_err() {
            tokio::task::yield_now().await;
        }
        test.next.send(Next::Commit).unwrap();
    };
    let (committed, ()) = tokio::join!(commit, meanwhile);
    assert_eq!(committed.unwrap().sequence, 1);

    drop(session);
    let runtime = thread::current().id();
    let Test { threads, .. } = test;
    let used = tokio::task::spawn_blocking(move || [threads.recv(), threads.recv()]);
    for used in used.await.unwrap() {
        assert_ne!(
            used.unwrap(),
            runtime,
            "commit and drop both touch the disk"
        );
    }
}

/// A caller that gives up cannot take its commit back, and the next one
/// still comes after it.
#[tokio::test]
async fn an_abandoned_commit_still_lands_first() {
    let test = test();
    let session = test.sessions.create(scope()).await.unwrap();
    {
        let mut first = Box::pin(session.commit(create(&session, "a")));
        tokio::select! {
            biased;
            _ = &mut first => unreachable!("it waits for the gate"),
            () = async {
                while test.started.try_recv().is_err() {
                    tokio::task::yield_now().await;
                }
            } => {},
        }
    }
    test.next.send(Next::Commit).unwrap();
    test.next.send(Next::Commit).unwrap();
    let second = session.commit(create(&session, "b")).await.unwrap();
    assert_eq!(second.sequence, 2);
    assert_eq!(saved(&test), ["a", "b"]);
}

#[tokio::test]
async fn a_writer_stays_closed_once_an_outcome_is_unknown() {
    for next in [Next::Fail, Next::Panic] {
        let test = test();
        let session = test.sessions.create(scope()).await.unwrap();
        test.next.send(next).unwrap();
        let failed = session.commit(create(&session, "a")).await;
        assert!(matches!(
            failed,
            Err(HandleError::Storage(Disk) | HandleError::Interrupted(_))
        ));
        let after = session.commit(create(&session, "b")).await;
        assert!(matches!(after, Err(HandleError::Closed)));
        let read = session.load(Target::Session).await;
        assert!(matches!(read, Err(HandleError::Closed)));
        // The lock went with the writer, so the session can be reopened.
        let again = test.sessions.open(scope(), UnixMillis(2)).await;
        assert!(again.is_ok());
    }
}

#[tokio::test]
async fn a_refused_commit_leaves_the_writer_open() {
    let sessions = Sessions::new(MemoryStore::default());
    let session = sessions.create(scope()).await.unwrap();
    let commit = Commit {
        writer: session.generation(),
        at: UnixMillis(1),
        transition: Transition::Stop {
            run: "none".parse().unwrap(),
        },
    };
    let refused = session.commit(commit).await;
    assert!(matches!(refused, Err(HandleError::Rejected(_))));
    assert!(session.load(Target::Session).await.is_ok());
    let busy = sessions.open(scope(), UnixMillis(2)).await;
    assert!(matches!(busy, Err(HandleError::Open(OpenError::Busy))));
    let view = sessions.view(scope(), UnixMillis(1)).await.unwrap();
    session.close().await.unwrap();
    sessions.open(scope(), UnixMillis(2)).await.unwrap();
    let generation = view.load(Target::Session).await.unwrap().session.generation;
    assert!(generation != crate::durable::Session::created().generation);
}

/// Yields its bytes only once told to.
struct Slow {
    started: Sender<()>,
    go: Receiver<()>,
    bytes: &'static [u8],
}

impl Read for Slow {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        if !self.bytes.is_empty() {
            self.started.send(()).unwrap();
            self.go.recv().unwrap();
        }
        self.bytes.read(buffer)
    }
}

/// Stop must never wait for an upload.
#[tokio::test]
async fn a_slow_attachment_holds_up_no_commit() {
    let sessions = Sessions::new(MemoryStore::default());
    let session = sessions.create(scope()).await.unwrap();
    let (started, on_started) = channel();
    let (go, on_go) = channel();
    let slow = Slow {
        started,
        go: on_go,
        bytes: b"image",
    };
    let meanwhile = async {
        while on_started.try_recv().is_err() {
            tokio::task::yield_now().await;
        }
        let commit = Commit {
            writer: session.generation(),
            at: UnixMillis(1),
            transition: Transition::CreateConversation {
                conversation: "a".parse().unwrap(),
            },
        };
        session.commit(commit).await.unwrap();
        go.send(()).unwrap();
    };
    let (stored, ()) = tokio::join!(session.store_content(slow), meanwhile);
    let content = stored.unwrap();
    assert_eq!(content, Content::of(b"image"));
    let copied = session.copy_content(content, Vec::new()).await.unwrap();
    assert_eq!(copied.as_deref(), Some(&b"image"[..]));
    let absent = session.copy_content(Content::of(b"x"), Vec::new()).await;
    assert!(absent.unwrap().is_none());
}
