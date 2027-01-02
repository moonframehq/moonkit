//! What saving every step adds to driven runs on a given disk:
//!
//! `cargo run --release -p moonkit-lumen-durable --example driven -- DIRECTORY`
//!
//! Name a directory on the file system to measure. `/tmp` is often in memory.
//! Each round is one request and its tool calls, all of which take no time
//! themselves. Add `rounds`, `prompts`, `batch` or `long` to print only one of
//! the tables.
//!
//! Add `edits` or `reads` and a number of rounds to make one such run on
//! SQLite instead, between two lines on standard error, so that
//! `strace -f -e trace=fsync,fdatasync,write` shows what it syncs.
use {
    async_trait::async_trait,
    moonkit_harness::{Approval, Host, RunnerEvent, ToolOutcome, Turn},
    moonkit_llm::{
        ChatMessage, CompletionResponse, Error as LlmError, EventStream, LlmProvider, StreamEvent,
        ToolCall, Usage,
    },
    moonkit_lumen::durable::{
        Action, Admission, Body, Clock, Commit, ConversationId, ConversationState, Destination,
        Driven, Driver, Head, MemoryStore, Outcome, Payload, Replay, RunHost, SessionScope,
        Sessions, Store, StoreWriter, Submission, SubmissionKind, Target, ToolPolicy, Transition,
        UnixMillis, WriteSession, submit,
    },
    moonkit_lumen_durable::{BootId, SqliteStore},
    serde_json::{Value, json},
    std::{
        env,
        error::Error,
        fs, io,
        path::PathBuf,
        sync::{Arc, Mutex, PoisonError},
        time::{Duration, Instant},
    },
    tempfile::TempDir,
};

type Result<T, E = Box<dyn Error + Send + Sync>> = std::result::Result<T, E>;

const NOW: UnixMillis = UnixMillis(1_000);
const ARGUMENTS: usize = 500;
const ROUNDS: usize = 100;
const REPEATS: usize = 5;

/// What this process has written, by its system calls.
fn written() -> Option<u64> {
    let io = fs::read_to_string("/proc/self/io").ok()?;
    let line = io.lines().find_map(|line| line.strip_prefix("wchar: "))?;
    line.parse().ok()
}

/// One prompt and what follows from it.
#[derive(Clone, Copy)]
struct Plan {
    rounds: usize,
    /// In one response, of which each is one round.
    calls: usize,
    /// What one call returns.
    bytes: usize,
    /// What the runner keeps of it.
    limit: Option<usize>,
    tool: &'static str,
}

impl Plan {
    /// One call in each round, which adds about 2.5 kB to the conversation.
    fn rounds(rounds: usize, tool: &'static str) -> Self {
        Self {
            rounds,
            calls: 1,
            bytes: 2_000,
            limit: None,
            tool,
        }
    }
}

/// Calls the tool until it has asked often enough, then answers.
struct Model {
    plan: Plan,
    asked: Arc<Mutex<Vec<Instant>>>,
}

#[async_trait]
impl LlmProvider for Model {
    fn name(&self) -> &str {
        "scripted"
    }

    fn id(&self) -> &str {
        "model"
    }

    fn supports_tools(&self) -> bool {
        true
    }

    /// Nothing is ever summarized.
    fn context_window(&self) -> u32 {
        u32::MAX
    }

    async fn complete(
        &self,
        _: &[ChatMessage],
        _: &[Value],
    ) -> std::result::Result<CompletionResponse, LlmError> {
        Err(LlmError::NotSent)
    }

    fn stream(&self, messages: Vec<ChatMessage>) -> EventStream<'_> {
        self.stream_with_tools(messages, Vec::new())
    }

    fn stream_with_tools(&self, _: Vec<ChatMessage>, _: Vec<Value>) -> EventStream<'_> {
        let number = {
            let mut asked = self.asked.lock().unwrap_or_else(PoisonError::into_inner);
            asked.push(Instant::now());
            asked.len()
        };
        let mut events = Vec::new();
        if number > self.plan.rounds {
            events.push(StreamEvent::Delta("done".into()));
        } else {
            let text = "x".repeat(ARGUMENTS);
            for index in 0..self.plan.calls {
                events.extend([
                    StreamEvent::ToolCallStart {
                        id: format!("call-{number}-{index}"),
                        name: self.plan.tool.into(),
                        index,
                        metadata: None,
                    },
                    StreamEvent::ToolCallArgumentsDelta {
                        index,
                        delta: json!({ "number": number, "index": index, "text": text })
                            .to_string(),
                    },
                    StreamEvent::ToolCallComplete { index },
                ]);
            }
        }
        events.push(StreamEvent::Done(Usage::default()));
        Box::pin(futures_util::stream::iter(events))
    }
}

struct Application {
    plan: Plan,
    asked: Arc<Mutex<Vec<Instant>>>,
}

#[async_trait]
impl Host for Application {
    fn event(&self, _: RunnerEvent) {}

    async fn sleep(&self, _: Duration) {
        std::future::pending().await
    }

    async fn approve(&self, _: &ToolCall) -> Approval {
        Approval::Allow
    }

    async fn execute(&self, call: &ToolCall) -> ToolOutcome {
        ToolOutcome::Success(json!({ "call": call.id, "text": "y".repeat(self.plan.bytes) }))
    }
}

#[async_trait]
impl RunHost for Application {
    fn turn(&self) -> Turn {
        let model = Model {
            plan: self.plan,
            asked: self.asked.clone(),
        };
        let mut turn = Turn::new(Arc::new(model), vec![ChatMessage::user("please")]);
        turn.tools = vec![json!({ "name": self.plan.tool, "parameters": { "type": "object" } })];
        turn.limits.max_iterations = self.plan.rounds + 1;
        if let Some(limit) = self.plan.limit {
            turn.limits.max_tool_result_bytes = limit;
        }
        turn
    }

    fn account(&self, _: &Arc<dyn LlmProvider>) -> Option<String> {
        Some("account".into())
    }

    fn policy(&self, call: &ToolCall) -> ToolPolicy {
        ToolPolicy {
            action: Action {
                tool: call.name.clone(),
                target: None,
            },
            replay: match self.plan.tool {
                "read" => Replay::Allowed,
                _ => Replay::Never,
            },
        }
    }
}

fn scope() -> Result<SessionScope> {
    let workspace = env::temp_dir().canonicalize()?;
    Ok(SessionScope::new("measure", workspace, "session".parse()?)?)
}

fn chat() -> Result<ConversationId> {
    Ok("chat".parse()?)
}

/// One conversation, prompted again and again.
struct Chat<W: StoreWriter> {
    session: Arc<WriteSession<W>>,
    /// Keeps the ids of each process apart.
    process: usize,
    prompts: usize,
}

struct Timed {
    /// From the prompt to its first request.
    start: Duration,
    rounds: Vec<Duration>,
}

impl<W: StoreWriter> Chat<W> {
    async fn create<S: Store<Writer = W>>(sessions: &Sessions<S>) -> Result<Self> {
        let session = Arc::new(sessions.create(scope()?).await?);
        let create = Commit {
            writer: session.generation(),
            at: NOW,
            transition: Transition::CreateConversation {
                conversation: chat()?,
            },
        };
        session.commit(create).await?;
        Ok(Self {
            session,
            process: 0,
            prompts: 0,
        })
    }

    async fn prompt(&mut self, plan: Plan) -> Result<Timed> {
        self.prompts += 1;
        let run = format!("run-{}-{}", self.process, self.prompts);
        let body = Body {
            kind: SubmissionKind::Prompt,
            destination: Destination("scripted/model".into()),
            input: Payload::new(1, "please"),
            attachments: Vec::new(),
        };
        let reset = self.session.generation().reset();
        let submission = Submission::freeze(run.parse()?, chat()?, reset, body);
        let asked = Arc::new(Mutex::new(Vec::new()));
        let host = Application {
            plan,
            asked: asked.clone(),
        };

        let start = Instant::now();
        let admission = submit(&self.session, submission, run.parse()?, NOW).await?;
        if !matches!(admission, Admission::Admitted { .. }) {
            return Err(format!("not admitted: {admission:?}").into());
        }
        let clock: Clock = Arc::new(|| NOW);
        let driver = Driver::new(self.session.clone(), run.parse()?, clock);
        let driven = driver.drive(&host).await?;
        if !matches!(driven, Driven::Finished(Outcome::Completed(_))) {
            return Err(format!("not completed: {driven:?}").into());
        }

        let asked = asked.lock().unwrap_or_else(PoisonError::into_inner);
        let rounds: Vec<_> = asked
            .windows(2)
            .filter_map(|pair| Some(pair.last()?.duration_since(*pair.first()?)))
            .collect();
        let first = asked.first().ok_or("nothing was asked")?;
        if rounds.len() != plan.rounds {
            return Err(format!("{} rounds", rounds.len()).into());
        }
        Ok(Timed {
            start: first.duration_since(start),
            rounds,
        })
    }

    /// How many entries the log has.
    async fn entries(&self) -> Result<u64> {
        let view = self.session.load(Target::Conversation(chat()?)).await?;
        match view.conversation.ok_or("no conversation")?.state {
            ConversationState::Live { head, .. } => Ok(head.0),
            ConversationState::Deleted => Err("deleted".into()),
        }
    }
}

/// A new store in a directory of its own.
struct Disk {
    _directory: TempDir,
    root: PathBuf,
    before: Option<u64>,
}

impl Disk {
    fn new(parent: &str) -> Result<(Self, Sessions<SqliteStore>)> {
        let directory = tempfile::tempdir_in(parent)?;
        let root = directory.path().join("sessions");
        let store = SqliteStore::new(&root, BootId::current().ok());
        let disk = Self {
            _directory: directory,
            root,
            before: written(),
        };
        Ok((disk, Sessions::new(store)))
    }

    /// Bytes written since this was created, and the size of both files.
    fn used(&self) -> Result<(u64, u64, u64)> {
        let now = written().zip(self.before);
        let written = now.map_or(0, |(now, before)| now - before);
        let mut sizes = [0, 0];
        for session in fs::read_dir(&self.root)? {
            let session = session?.path();
            for (size, name) in sizes.iter_mut().zip(["session.db", "session.db-wal"]) {
                *size += fs::metadata(session.join(name))?.len();
            }
        }
        let [database, log] = sizes;
        Ok((written / 1_000, database / 1_000, log / 1_000))
    }
}

fn percentiles(times: &mut [Duration]) -> String {
    times.sort_unstable();
    let at = |percent: usize| {
        let time = times.get(times.len() * percent / 100);
        time.map_or(0.0, |time| time.as_secs_f64() * 1000.0)
    };
    format!("{:>8.3} {:>8.3}", at(50), at(95))
}

fn last_ten(times: &[Duration]) -> String {
    let from = times.len().saturating_sub(10);
    percentiles(&mut times.get(from..).unwrap_or_default().to_vec())
}

fn title(text: &str) {
    let load = fs::read_to_string("/proc/loadavg").unwrap_or_default();
    let load = load.split(' ').take(1).collect::<String>();
    println!("\n{text} (load {load}; times are p50 and p95 in ms)");
}

async fn rounds(directory: &str) -> Result<()> {
    title(&format!("One run of {ROUNDS} rounds, {REPEATS} times"));
    for tool in ["edit", "read"] {
        let (mut memory, mut saved) = (Vec::new(), Vec::new());
        // In turn, so that both see the same load on the machine.
        for _ in 0..REPEATS {
            let mut chat = Chat::create(&Sessions::new(MemoryStore::default())).await?;
            memory.extend(chat.prompt(Plan::rounds(ROUNDS, tool)).await?.rounds);
            let (_disk, sessions) = Disk::new(directory)?;
            let mut chat = Chat::create(&sessions).await?;
            saved.extend(chat.prompt(Plan::rounds(ROUNDS, tool)).await?.rounds);
            chat.session.abandon().await;
        }
        println!("{tool}, memory {}", percentiles(&mut memory));
        println!("{tool}, SQLite {}", percentiles(&mut saved));
    }

    title("One run of edits by its length");
    println!("rounds  written kB  kB/round  database kB  log kB  last ten rounds");
    for rounds in [25, 50, 100, 200, 400] {
        let (disk, sessions) = Disk::new(directory)?;
        let mut chat = Chat::create(&sessions).await?;
        let times = chat.prompt(Plan::rounds(rounds, "edit")).await?;
        let (written, database, log) = disk.used()?;
        println!(
            "{rounds:>6} {written:>11} {:>9} {database:>12} {log:>7} {}",
            written / rounds as u64,
            last_ten(&times.rounds),
        );
        chat.session.abandon().await;
    }
    Ok(())
}

async fn prompts(directory: &str) -> Result<()> {
    title("One conversation, three rounds of edits for each prompt");
    println!(
        "prompts  entries  written kB  kB/prompt  database kB  log kB  \
         last ten: to first request, round; the same in memory"
    );
    for prompts in [10, 50, 200] {
        let (disk, sessions) = Disk::new(directory)?;
        let mut chat = Chat::create(&sessions).await?;
        let mut memory = Chat::create(&Sessions::new(MemoryStore::default())).await?;
        let (mut starts, mut rounds) = (Vec::new(), Vec::new());
        let (mut memory_starts, mut memory_rounds) = (Vec::new(), Vec::new());
        for prompt in 1..=prompts {
            let timed = chat.prompt(Plan::rounds(3, "edit")).await?;
            let in_memory = memory.prompt(Plan::rounds(3, "edit")).await?;
            if prompt + 10 > prompts {
                starts.push(timed.start);
                rounds.extend(timed.rounds);
                memory_starts.push(in_memory.start);
                memory_rounds.extend(in_memory.rounds);
            }
        }
        let (written, database, log) = disk.used()?;
        println!(
            "{prompts:>7} {:>8} {written:>11} {:>10} {database:>12} {log:>7} {} {} {} {}",
            chat.entries().await?,
            written / prompts,
            percentiles(&mut starts),
            percentiles(&mut rounds),
            percentiles(&mut memory_starts),
            percentiles(&mut memory_rounds),
        );
        chat.session.abandon().await;
    }
    Ok(())
}

async fn batch(directory: &str) -> Result<()> {
    const TIMES: usize = 20;
    title(&format!(
        "One batch of ten edits of 200 kB each, {TIMES} times"
    ));
    println!("results in the log  written kB  database kB  log kB  batch; in memory");
    for (name, limit) in [("whole", Some(1_000_000)), ("first 50 kB", None)] {
        let plan = Plan {
            rounds: 1,
            calls: 10,
            bytes: 200_000,
            limit,
            tool: "edit",
        };
        let (mut saved, mut memory) = (Vec::new(), Vec::new());
        let mut used = (0, 0, 0);
        for _ in 0..TIMES {
            let (disk, sessions) = Disk::new(directory)?;
            let mut chat = Chat::create(&sessions).await?;
            saved.extend(chat.prompt(plan).await?.rounds);
            used = disk.used()?;
            chat.session.abandon().await;
            let mut chat = Chat::create(&Sessions::new(MemoryStore::default())).await?;
            memory.extend(chat.prompt(plan).await?.rounds);
        }
        let (written, database, log) = used;
        println!(
            "{name:<18} {written:>11} {database:>12} {log:>7} {} {}",
            percentiles(&mut saved),
            percentiles(&mut memory)
        );
    }
    Ok(())
}

/// Opens the conversation and prompts it once, over and over.
async fn long(directory: &str) -> Result<()> {
    const TIMES: usize = 30;
    const ENTRIES: u64 = 10_000;
    let (disk, sessions) = Disk::new(directory)?;
    let mut chat = Chat::create(&sessions).await?;
    // Large batches, because a request holds the conversation so far.
    let fill = Plan {
        calls: 9,
        ..Plan::rounds(50, "read")
    };
    while chat.entries().await? < ENTRIES {
        chat.prompt(fill).await?;
    }
    title(&format!("A log of {} entries", chat.entries().await?));
    let (_, database, _) = disk.used()?;
    println!("database: {database} kB");
    let answer = Plan::rounds(0, "read");
    let (mut opens, mut crashed) = (Vec::new(), Vec::new());
    let (mut reads, mut starts, mut next) = (Vec::new(), Vec::new(), Vec::new());
    let mut session = chat.session;
    for process in 1..=TIMES {
        for is_clean in [true, false] {
            if is_clean {
                let whole = Arc::into_inner(session).ok_or("the session is in use")?;
                whole.close().await?;
            } else {
                session.abandon().await;
            }
            let start = Instant::now();
            session = Arc::new(sessions.open(scope()?, NOW).await?);
            let times = if is_clean {
                &mut opens
            } else {
                &mut crashed
            };
            times.push(start.elapsed());
        }

        let start = Instant::now();
        let mut after = Head::default();
        loop {
            let page = session.entries(self::chat()?, after, 64).await?;
            let Some(last) = page.last() else {
                break;
            };
            after = last.header.head;
        }
        reads.push(start.elapsed());

        let mut chat = Chat {
            session,
            process,
            prompts: 0,
        };
        starts.push(chat.prompt(answer).await?.start);
        next.push(chat.prompt(answer).await?.start);
        session = chat.session;
    }
    session.abandon().await;
    println!("open after close               {}", percentiles(&mut opens));
    println!(
        "open after a crash             {}",
        percentiles(&mut crashed)
    );
    println!(
        "prompt to its first request    {}",
        percentiles(&mut starts)
    );
    println!("the same for the prompt after  {}", percentiles(&mut next));
    println!("of which reading the log       {}", percentiles(&mut reads));
    Ok(())
}

fn announce(line: &str) {
    let _ = io::Write::write_all(&mut io::stderr(), format!("step {line}\n").as_bytes());
}

async fn traced(directory: &str, tool: &'static str, rounds: usize) -> Result<()> {
    let (_disk, sessions) = Disk::new(directory)?;
    announce("start");
    let mut chat = Chat::create(&sessions).await?;
    chat.prompt(Plan::rounds(rounds, tool)).await?;
    announce("end");
    chat.session.abandon().await;
    Ok(())
}

#[tokio::main(flavor = "current_thread")]
async fn main() -> Result<()> {
    let arguments = env::args().skip(1).collect::<Vec<_>>();
    let arguments = arguments.iter().map(String::as_str).collect::<Vec<_>>();
    match arguments[..] {
        [directory] => {
            rounds(directory).await?;
            prompts(directory).await?;
            batch(directory).await?;
            long(directory).await
        },
        [directory, "rounds"] => rounds(directory).await,
        [directory, "prompts"] => prompts(directory).await,
        [directory, "batch"] => batch(directory).await,
        [directory, "long"] => long(directory).await,
        [directory, "edits", rounds] => traced(directory, "edit", rounds.parse()?).await,
        [directory, "reads", rounds] => traced(directory, "read", rounds.parse()?).await,
        _ => Err("name a directory on the file system to measure, then perhaps a table".into()),
    }
}
