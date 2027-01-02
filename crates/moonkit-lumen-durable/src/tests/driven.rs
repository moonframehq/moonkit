//! A driven run whose process is really killed, and the processes after it.
//!
//! What was requested and run is counted in files that the scripted model and
//! tools write themselves, never by asking the store.
mod outside;

use {
    self::outside::{Application, Notes, Planned, results},
    super::{process, support::*},
    crate::{
        Error, SqliteReader, SqliteStore, SqliteWriter,
        disk::{Disk, Moment, Step},
    },
    moonkit_llm::ChatMessage,
    moonkit_lumen::durable::{
        Admission, Answer, Body, Clock, Commit, Destination, Driven, Driver, Effect, Entry,
        Evidence, Failure, FinalAnswer, FoundOut, HandleError, Head, OpenError, Outcome, Phase,
        Review, Run, SessionScope, Sessions, Store, StoreReader, Submission, SubmissionKind,
        Target, Terminal, UnixMillis, history, submit,
    },
    serde::{Deserialize, Serialize},
    std::{
        collections::BTreeSet,
        env, fs,
        path::Path,
        sync::{
            Arc,
            atomic::{AtomicUsize, Ordering},
        },
    },
    tempfile::TempDir,
};

const WORK: &str = "MOONKIT_DRIVEN_TEST_WORK";

/// What one child process is told.
#[derive(Clone, Serialize, Deserialize)]
struct Work {
    root: String,
    calls: Vec<Planned>,
    iterations: usize,
    stop: Stop,
    /// Whether a person is there to answer a review.
    answers: bool,
}

#[derive(Clone, Serialize, Deserialize)]
enum Stop {
    Never,
    InCall(String),
    /// This many commits of this process are on record, and it does not know
    /// about the last one yet.
    AfterCommit(usize),
}

/// Counts the commits of this process and stops right after one of them.
struct Counting {
    store: SqliteStore,
    commits: Arc<AtomicUsize>,
    stop: Option<usize>,
}

impl Counting {
    fn disk(&self) -> Disk {
        let (commits, stop) = (self.commits.clone(), self.stop);
        with_hook(Box::new(move |step, moment| {
            if (step, moment) == (Step::Commit, Moment::After) {
                let now = commits.fetch_add(1, Ordering::Relaxed) + 1;
                if stop == Some(now) {
                    process::wait_for_the_kill(&format!("commit {now}"));
                }
            }
            Ok(())
        }))
    }
}

impl Store for Counting {
    type Error = Error;
    type Reader = SqliteReader;
    type Writer = SqliteWriter;

    fn create(&self, scope: &SessionScope) -> Result<SqliteWriter, OpenError<Error>> {
        self.store.create_on(scope, self.disk())
    }

    fn open(&self, scope: &SessionScope, at: UnixMillis) -> Result<SqliteWriter, OpenError<Error>> {
        self.store.open_on(scope, at, self.disk())
    }

    fn view(&self, scope: &SessionScope, at: UnixMillis) -> Result<SqliteReader, OpenError<Error>> {
        self.store.view(scope, at)
    }
}

fn store(root: &Path) -> SqliteStore {
    SqliteStore::new(root.join("sessions"), Some(boot('a')))
}

/// Every process does the same: open the session or create it, submit the one
/// prompt, and drive its run if it is not over.
#[tokio::test]
async fn child_process() {
    let Ok(work) = env::var(WORK) else {
        return;
    };
    let work: Work = serde_json::from_str(&work).unwrap();
    let root = Path::new(&work.root);
    let notes = Notes(root.into());
    let (hangs, stop) = match work.stop {
        Stop::Never => (None, None),
        Stop::InCall(call) => (Some(call), None),
        Stop::AfterCommit(number) => (None, Some(number)),
    };
    let commits = Arc::new(AtomicUsize::new(0));
    let sessions = Sessions::new(Counting {
        store: store(root),
        commits: commits.clone(),
        stop,
    });
    let session = match sessions.open(scope("one"), NOW).await {
        Ok(session) => session,
        Err(HandleError::Open(OpenError::Unknown)) => sessions.create(scope("one")).await.unwrap(),
        Err(error) => panic!("{error}"),
    };
    if session.conversations().await.unwrap().is_empty() {
        let create = Commit {
            writer: session.generation(),
            at: NOW,
            transition: create_chat(),
        };
        session.commit(create).await.unwrap();
    }
    let session = Arc::new(session);

    // As a client does, which freezes the submission before it first sends it.
    let frozen = root.join("submission");
    if !frozen.exists() {
        let body = Body {
            kind: SubmissionKind::Prompt,
            destination: Destination("scripted/model".into()),
            input: bytes("please"),
            attachments: Vec::new(),
        };
        let reset = session.generation().reset();
        let submission = Submission::freeze(id("prompt"), id("chat"), reset, body);
        fs::write(&frozen, serde_json::to_vec(&submission).unwrap()).unwrap();
    }
    let submission = serde_json::from_slice(&fs::read(&frozen).unwrap()).unwrap();
    match submit(&session, submission, id("run"), NOW).await.unwrap() {
        Admission::Admitted { .. } => notes.add("told", "admitted"),
        Admission::Running { .. } => notes.add("told", "running"),
        Admission::Settled { outcome, .. } => {
            notes.add("told", &format!("settled: {}", text(&outcome)));
            return;
        },
        admission @ Admission::AnswerExpired { .. } => panic!("{admission:?}"),
    }

    let clock: Clock = Arc::new(|| NOW);
    let driver = Driver::new(session.clone(), id("run"), clock);
    let host = Application::new(root, &work.calls, work.iterations, hangs);
    let outcome = loop {
        let reviews = match driver.drive(&host).await.unwrap() {
            Driven::Finished(outcome) => break outcome,
            Driven::Review(reviews) => reviews,
            driven @ Driven::Parked(_) => panic!("{driven:?}"),
        };
        for review in &reviews {
            notes.add("told", &match review {
                Review::Effect(effect) => format!("review {}", target(effect)),
                Review::Attempt(attempt) => format!("request {}", attempt.number),
                Review::Held { .. } | Review::Unconfirmed => panic!("{review:?}"),
            });
        }
        if !work.answers {
            return;
        }
        for review in reviews {
            let effect = match review {
                Review::Effect(effect) => effect,
                Review::Attempt(attempt) => {
                    driver.ask_again(attempt.number).await.unwrap();
                    continue;
                },
                Review::Held { .. } | Review::Unconfirmed => panic!("{review:?}"),
            };
            // The person looks at what the tool did.
            let call = target(&effect);
            let planned = work.calls.iter().find(|planned| planned.id == call);
            let found = if notes.read("begun").contains(&call) {
                FoundOut::Done(planned.unwrap().outcome())
            } else {
                FoundOut::NotDone
            };
            let by = Evidence::Person;
            driver.resolve(&effect, found, by).await.unwrap();
        }
    };
    notes.add("told", &format!("finished: {}", text(&outcome)));
    notes.add("commits", &commits.load(Ordering::Relaxed).to_string());
}

fn target(effect: &Effect) -> String {
    effect.action.target().unwrap().to_owned()
}

fn text(outcome: &Outcome) -> String {
    match outcome {
        Outcome::Completed(Answer::Kept { answer, .. }) => FinalAnswer::read(answer).unwrap().text,
        Outcome::Failed(Failure::Limit) => "limit".into(),
        Outcome::Completed(Answer::Expired) | Outcome::Failed(_) | Outcome::Cancelled => {
            panic!("{outcome:?}")
        },
    }
}

/// A session directory, and the processes that work on it one after another.
struct Scene {
    root: TempDir,
    work: Work,
}

/// Everything that must not depend on how many processes it took.
#[derive(Debug, PartialEq)]
struct Left {
    messages: Vec<ChatMessage>,
    entries: Vec<Entry>,
    run: Run,
}

impl Scene {
    fn new(third: &str, iterations: usize) -> Self {
        Self::with_calls(
            &[("a", "edit"), ("b", "read"), ("c", third)],
            10,
            iterations,
        )
    }

    fn with_calls(calls: &[(&str, &str)], bytes: usize, iterations: usize) -> Self {
        let calls = calls.iter().map(|(id, tool)| Planned {
            id: (*id).into(),
            tool: (*tool).into(),
            bytes,
        });
        let root = TempDir::new().unwrap();
        let work = Work {
            root: root.path().to_str().unwrap().into(),
            calls: calls.collect(),
            iterations,
            stop: Stop::Never,
            answers: true,
        };
        Self { root, work }
    }

    fn notes(&self) -> Notes {
        Notes(self.root.path().into())
    }

    fn process(&self, change: impl FnOnce(&mut Work)) -> Option<String> {
        let mut work = self.work.clone();
        change(&mut work);
        let work = serde_json::to_string(&work).unwrap();
        process::run("tests::driven::child_process", &[(WORK, &work)])
    }

    fn run(&self) -> Run {
        let reader = store(self.root.path()).view(&scope("one"), NOW).unwrap();
        reader.load(&Target::Run(id("run"))).unwrap().run.unwrap()
    }

    async fn left(&self) -> Left {
        let run = self.run();
        assert!(matches!(run.phase, Phase::Finished { .. }), "{run:?}");
        let sessions = Sessions::new(store(self.root.path()));
        let session = sessions.open(scope("one"), NOW).await.unwrap();
        let entries = session.entries(id("chat"), Head::default(), 100).await;
        Left {
            messages: history(&session, &id("chat")).await.unwrap(),
            entries: entries.unwrap(),
            run,
        }
    }
}

/// Three ordered calls, killed during the third.
#[tokio::test]
async fn a_killed_process_continues_at_the_interrupted_call() {
    for third in ["read", "edit"] {
        // The saved limit decides, so the next process gets the other one.
        for (iterations, later, end) in [(25, 1, "done"), (1, 25, "limit")] {
            let case = format!("{third}, {iterations} iterations");
            let whole = Scene::new(third, iterations);
            assert_eq!(whole.process(|_| {}), None);
            let finished = format!("finished: {end}");
            assert_eq!(whole.notes().read("told"), ["admitted", &finished]);

            let cut = Scene::new(third, iterations);
            let notes = cut.notes();
            let reached = cut.process(|work| work.stop = Stop::InCall("c".into()));
            assert_eq!(reached.as_deref(), Some("call c"), "{case}");
            assert_eq!(notes.requests().len(), 1, "{case}");
            assert_eq!(notes.read("begun"), ["a", "b", "c"], "{case}");
            assert_eq!(notes.read("ended"), ["a", "b"], "{case}");

            if third == "edit" {
                // Nobody answers, so nothing happens.
                let alone = cut.process(|work| {
                    work.answers = false;
                    work.iterations = later;
                });
                assert_eq!(alone, None);
                assert_eq!(notes.read("told"), ["admitted", "running", "review c"]);
                assert_eq!(notes.requests().len(), 1, "{case}");
                assert_eq!(notes.read("begun"), ["a", "b", "c"], "{case}");
            }
            assert_eq!(cut.process(|work| work.iterations = later), None);

            let told = notes.read("told");
            assert_eq!(told.last(), Some(&finished), "{case}");
            let (begun, ended): (&[&str], &[&str]) = match third {
                "read" => (&["a", "b", "c", "c"], &["a", "b", "c"]),
                _ => (&["a", "b", "c"], &["a", "b"]),
            };
            assert_eq!(notes.read("begun"), begun, "{case}");
            assert_eq!(notes.read("ended"), ended, "{case}");

            // The same requests, of which one is the first.
            let requests = notes.requests();
            assert_eq!(requests, whole.notes().requests(), "{case}");
            let first = requests.iter().filter(|request| results(request) == 0);
            assert_eq!(first.count(), 1, "{case}");

            let left = cut.left().await;
            assert_eq!(left, whole.left().await, "{case}");
            assert_eq!(results(&left.messages), 3, "{case}");
            let used = if iterations == 1 {
                10
            } else {
                1_010
            };
            assert_eq!(left.run.usage.input_tokens, used, "{case}");
        }
    }
}

#[tokio::test]
async fn a_process_killed_before_it_hears_of_the_end_finds_the_answer() {
    let whole = Scene::new("edit", 25);
    assert_eq!(whole.process(|_| {}), None);
    let commits = whole.notes().read("commits");
    let last: usize = commits[0].parse().unwrap();

    for (commit, is_over) in [(last, true), (last - 1, false)] {
        let cut = Scene::new("edit", 25);
        let notes = cut.notes();
        let reached = cut.process(|work| work.stop = Stop::AfterCommit(commit));
        assert_eq!(reached, Some(format!("commit {commit}")));
        // The answer is on record, and nobody was told.
        assert_eq!(notes.read("told"), ["admitted"]);
        let phase = cut.run().phase;
        let completed = matches!(phase, Phase::Finished {
            terminal: Terminal::Completed,
            ..
        });
        assert_eq!(completed, is_over, "{phase:?}");

        assert_eq!(cut.process(|_| {}), None);
        let told: &[&str] = if is_over {
            &["admitted", "settled: done"]
        } else {
            // The response was saved with the end of the run in it.
            &["admitted", "running", "finished: done"]
        };
        assert_eq!(notes.read("told"), told);
        assert_eq!(notes.requests(), whole.notes().requests());
        assert_eq!(notes.requests().len(), 2);
        assert_eq!(notes.read("begun"), ["a", "b", "c"]);
        assert_eq!(notes.read("ended"), ["a", "b", "c"]);
        assert_eq!(cut.left().await, whole.left().await);
    }
}

/// Killed after each of its commits in turn, so between every two of them.
#[tokio::test]
async fn a_batch_with_large_results_survives_a_kill_after_any_commit() {
    const LARGE: usize = 200_000;
    let scene = || Scene::with_calls(&[("a", "edit"), ("b", "read")], LARGE, 25);
    let whole = scene();
    assert_eq!(whole.process(|_| {}), None);
    let commits: usize = whole.notes().read("commits")[0].parse().unwrap();
    let expected = whole.left().await;
    let long = expected.messages.iter().filter(
        |message| matches!(message, ChatMessage::Tool { content, .. } if content.len() > LARGE),
    );
    assert_eq!(long.count(), 2);

    let mut most_kept = BTreeSet::new();
    for commit in 1..=commits {
        let cut = scene();
        let notes = cut.notes();
        let reached = cut.process(|work| work.stop = Stop::AfterCommit(commit));
        assert_eq!(reached, Some(format!("commit {commit}")));
        let viewer = store(cut.root.path()).view(&scope("one"), NOW).unwrap();
        let kept = viewer.kept(&id("run")).unwrap();
        assert!(kept.iter().all(|kept| kept.payload.bytes.len() > LARGE));
        most_kept.insert(kept.len());
        drop(viewer);

        assert_eq!(cut.process(|_| {}), None, "{commit}");
        let told = notes.read("told");
        let asked = told.iter().filter(|line| line.starts_with("request"));
        // The kill came before the request went out, so none was made twice.
        let asked = u32::try_from(asked.count()).unwrap();
        assert!(asked <= 1, "{commit}: {told:?}");
        assert_eq!(notes.requests(), whole.notes().requests(), "{commit}");
        for file in ["begun", "ended"] {
            assert_eq!(notes.read(file), ["a", "b"], "{commit}");
        }
        let mut left = cut.left().await;
        assert_eq!(left.run.attempts, expected.run.attempts + asked, "{commit}");
        left.run.attempts = expected.run.attempts;
        assert_eq!(left, expected, "{commit}");
        // The log has the results now, and nothing else does.
        let viewer = store(cut.root.path()).view(&scope("one"), NOW).unwrap();
        assert!(viewer.kept(&id("run")).unwrap().is_empty(), "{commit}");
    }
    assert_eq!(most_kept, [0, 1, 2].into());
}
