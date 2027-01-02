use {
    crate::{
        BootId, Error, SqliteStore, SqliteWriter,
        disk::{Disk, Hook, Moment, Step},
        files::Files,
        marker::{Found, Marker, State},
    },
    moonkit_llm::{CompletionResponse, ToolCall, Usage},
    moonkit_lumen::durable::{
        Action, Addition, Admit, Attachment, AttemptOutcome, Body, Budget, Commit, CommitError,
        Committed, Content, Destination, EffectState, Evidence, Finding, Generation, Head, Intent,
        OpenError, Payload, Replay, ResetGeneration, Responded, Response, SessionScope,
        SessionStatus, Store, StoreReader, StoreWriter, Submission, SubmissionKind, Target, TaskId,
        ToolOutcome, ToolResult, Transition, UnixMillis, View,
    },
    std::{
        fmt::Debug,
        io::{self, Read, Write},
        str::FromStr,
        sync::{Arc, Mutex},
    },
    tempfile::TempDir,
};

pub(super) const NOW: UnixMillis = UnixMillis(1_000);

pub(super) fn id<T: FromStr<Err: Debug>>(id: &str) -> T {
    id.parse().unwrap()
}

pub(super) fn boot(name: char) -> BootId {
    name.to_string().repeat(8).parse().unwrap()
}

pub(super) fn scope(session: &str) -> SessionScope {
    let workspace = if cfg!(windows) {
        r"C:\workspace"
    } else {
        "/workspace"
    };
    SessionScope::new("test", workspace, id(session)).unwrap()
}

/// A directory with one session in it, as seen from boot `a`.
pub(super) struct Sandbox {
    pub(super) root: TempDir,
    pub(super) store: SqliteStore,
}

impl Sandbox {
    pub(super) fn new() -> Self {
        let root = TempDir::new().unwrap();
        let store = SqliteStore::new(root.path().join("sessions"), Some(boot('a')));
        Self { root, store }
    }

    /// A session left open with everything in it: an admitted submission with
    /// an attachment, and an edit without an outcome.
    pub(super) fn crashed() -> Self {
        let sandbox = Self::new();
        let mut writer = sandbox.store.create(&scope("one")).unwrap();
        start_edit(&mut writer);
        sandbox
    }

    pub(super) fn closed() -> Self {
        let sandbox = Self::crashed();
        sandbox.open('a').close().unwrap();
        sandbox
    }

    /// The same files after the machine restarted as `name`.
    pub(super) fn on(&self, name: char) -> SqliteStore {
        SqliteStore::new(self.root.path().join("sessions"), Some(boot(name)))
    }

    pub(super) fn try_open(&self, name: char) -> Result<SqliteWriter, OpenError<Error>> {
        self.on(name).open(&scope("one"), NOW)
    }

    pub(super) fn open(&self, name: char) -> SqliteWriter {
        self.try_open(name).unwrap()
    }

    pub(super) fn files(&self) -> Files {
        Files::existing(&self.store.path(&scope("one")))
            .unwrap()
            .unwrap()
    }

    pub(super) fn state(&self) -> Option<State> {
        marker(&self.files()).map(|marker| marker.state)
    }
}

pub(super) fn marker(files: &Files) -> Option<Marker> {
    match Found::read(files).unwrap() {
        Found::Missing | Found::Unreadable => None,
        Found::Marker(marker) => Some(marker),
    }
}

pub(super) fn session(reader: &impl StoreReader) -> View {
    reader.load(&Target::Session).unwrap()
}

pub(super) fn is_held(reader: &impl StoreReader) -> bool {
    match session(reader).session.status {
        SessionStatus::Open => false,
        SessionStatus::Held { .. } => true,
    }
}

pub(super) fn generation(reader: &impl StoreReader) -> Generation {
    session(reader).session.generation
}

pub(super) fn open_effects(reader: &impl StoreReader) -> Vec<String> {
    let effects = session(reader).effects.into_iter();
    effects.map(|effect| effect.id.to_string()).collect()
}

pub(super) fn commit(
    writer: &mut SqliteWriter,
    transition: Transition,
) -> Result<Committed, CommitError<Error>> {
    let commit = Commit {
        writer: generation(writer),
        at: NOW,
        transition,
    };
    writer.commit(commit)
}

pub(super) fn bytes(text: &str) -> Payload {
    Payload::new(1, text)
}

pub(super) const ATTACHED: &[u8] = b"attached bytes";

pub(super) fn keep(writer: &mut SqliteWriter, bytes: &[u8]) -> Result<Content, Error> {
    let mut staged = writer.stage()?;
    staged.write_all(bytes).unwrap();
    writer.keep(staged)
}

pub(super) fn read(reader: &impl StoreReader, content: Content) -> Option<io::Result<Vec<u8>>> {
    let mut stored = reader.content(content).unwrap()?;
    let mut bytes = Vec::new();
    Some(stored.read_to_end(&mut bytes).map(|_| bytes))
}

pub(super) fn create_chat() -> Transition {
    Transition::CreateConversation {
        conversation: id("chat"),
    }
}

pub(super) fn admit(reset: ResetGeneration, run: &str) -> Transition {
    let body = Body {
        kind: SubmissionKind::Prompt,
        destination: Destination("scripted".into()),
        input: bytes(run),
        attachments: vec![Attachment {
            name: "a".into(),
            media_type: "text/plain".into(),
            content: Content::of(ATTACHED),
        }],
    };
    let submission = Submission::freeze(id(&format!("p-{run}")), id("chat"), reset, body);
    Transition::Admit(Box::new(Admit {
        submission,
        run: id(run),
        state: bytes("first state"),
    }))
}

pub(super) fn begin(run: &str, head: u64) -> Transition {
    Transition::BeginAttempt {
        run: id(run),
        head: Head(head),
        destination: Destination("scripted".into()),
        budget: Budget::default(),
    }
}

pub(super) fn respond(run: &str, attempt: u32, tasks: &[&str]) -> Transition {
    let tool_calls = tasks.iter().map(|task| ToolCall {
        id: format!("call-{task}"),
        name: "tool".into(),
        arguments: serde_json::Value::Null,
        argument_diagnostic: None,
        metadata: None,
    });
    let completion = CompletionResponse {
        text: Some("text".into()),
        reasoning: None,
        tool_calls: tool_calls.collect(),
        usage: Usage::default(),
    };
    let mut ids = tasks.iter().map(|task| id::<TaskId>(task));
    Transition::RecordAttempt {
        run: id(run),
        attempt,
        outcome: AttemptOutcome::Responded(Responded {
            response: Response::new(&completion, || ids.next().unwrap()),
            state: Some(bytes("response taken")),
            added: None,
        }),
    }
}

pub(super) fn not_accepted(run: &str, attempt: u32) -> Transition {
    Transition::RecordAttempt {
        run: id(run),
        attempt,
        outcome: AttemptOutcome::NotAccepted {
            state: Some(bytes("retry")),
        },
    }
}

pub(super) fn intend(run: &str, task: &str, effect: &str, replay: Replay) -> Transition {
    Transition::IntendTool {
        run: id(run),
        task: id(task),
        intent: Intent {
            effect: id(effect),
            action: Action {
                tool: "edit_file".into(),
                target: Some(format!("{effect}.rs")),
            },
            replay,
            evidence: bytes("before and after"),
        },
    }
}

pub(super) fn record(run: &str, effect: &str) -> Transition {
    Transition::RecordTool {
        run: id(run),
        effect: id(effect),
        outcome: ToolOutcome {
            result: ToolResult::Success(bytes("ok")),
            effect: EffectState::Completed,
        },
    }
}

pub(super) fn advance(run: &str, head: u64) -> Transition {
    Transition::Advance {
        run: id(run),
        head: Head(head),
        state: Some(bytes("next state")),
        added: Some(Addition {
            head: Head(head),
            entries: vec![bytes("batch")],
            log: bytes("log"),
            steering: Vec::new(),
        }),
    }
}

pub(super) fn stop(run: &str) -> Transition {
    Transition::Stop { run: id(run) }
}

/// What a person who checked says about an action of an earlier writer.
pub(super) fn not_done(run: &str, effect: &str) -> Transition {
    Transition::ResolveEffect {
        run: id(run),
        effect: id(effect),
        finding: Finding::NotDone,
        by: Evidence::Person,
    }
}

/// From a new session to an edit that was dispatched.
pub(super) fn start_edit(writer: &mut SqliteWriter) {
    keep(writer, ATTACHED).unwrap();
    let reset = generation(writer).reset();
    for transition in [
        create_chat(),
        admit(reset, "run"),
        begin("run", 0),
        respond("run", 1, &["a", "b"]),
        intend("run", "a", "e1", Replay::Never),
    ] {
        commit(writer, transition).unwrap();
    }
}

pub(super) type Trace = Arc<Mutex<Vec<(Step, Moment)>>>;

pub(super) fn with_hook(hook: Hook) -> Disk {
    Disk { hook: Some(hook) }
}

pub(super) fn traced() -> (Disk, Trace) {
    let trace = Trace::default();
    let seen = trace.clone();
    let disk = with_hook(Box::new(move |step, moment| {
        seen.lock().unwrap().push((step, moment));
        Ok(())
    }));
    (disk, trace)
}

/// The steps that finished since the last call.
pub(super) fn finished(trace: &Trace) -> Vec<Step> {
    std::mem::take(&mut *trace.lock().unwrap())
        .into_iter()
        .filter(|(_, moment)| *moment == Moment::After)
        .map(|(step, _)| step)
        .collect()
}

/// Fail the event at `index`, counting both sides of each step.
pub(super) fn failing_at(index: usize) -> Disk {
    let mut next = 0;
    with_hook(Box::new(move |_, _| {
        let now = next;
        next += 1;
        if now == index {
            return Err(injected());
        }
        Ok(())
    }))
}

pub(super) fn injected() -> Error {
    Error::Io {
        path: "injected".into(),
        source: io::Error::other("injected failure"),
    }
}
