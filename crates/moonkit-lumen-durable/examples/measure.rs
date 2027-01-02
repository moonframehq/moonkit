//! What a session costs on a given disk:
//!
//! `cargo run --release -p moonkit-lumen-durable --example measure -- DIRECTORY`
//!
//! Name a directory on the file system to measure. `/tmp` is often in memory.
//! Add `steps` to run each step a few times instead, and name it on standard
//! error first, so that `strace -f -e trace=fsync,fdatasync,write` shows which
//! one syncs.
use {
    moonkit_llm::{CompletionResponse, ToolCall, Usage},
    moonkit_lumen::durable::{
        Action, Addition, Admit, AttemptOutcome, Body, Budget, Commit, Destination, EffectState,
        Generation, Head, Intent, Payload, Replay, Responded, Response, SessionId, SessionScope,
        Store, StoreReader, StoreWriter, Submission, SubmissionKind, Target, ToolOutcome,
        ToolResult, Transition, UnixMillis,
    },
    moonkit_lumen_durable::{BootId, SqliteStore, SqliteWriter},
    std::{
        collections::BTreeMap,
        env,
        error::Error,
        io::Write,
        time::{Duration, Instant},
    },
};

type Result<T, E = Box<dyn Error>> = std::result::Result<T, E>;

const NOW: UnixMillis = UnixMillis(1_000);
const LONG: u64 = 10_000;

struct Measure {
    times: BTreeMap<&'static str, Vec<Duration>>,
    /// Name each step on standard error.
    name_steps: bool,
}

impl Measure {
    fn time<T, E>(
        &mut self,
        name: &'static str,
        work: impl FnOnce() -> Result<T, E>,
    ) -> Result<T, E> {
        if self.name_steps {
            announce(name);
        }
        let start = Instant::now();
        let value = work();
        self.times.entry(name).or_default().push(start.elapsed());
        value
    }

    fn report(mut self) {
        println!("{:<28} {:>6} {:>9} {:>9}", "", "count", "p50 ms", "p95 ms");
        for (name, times) in &mut self.times {
            times.sort_unstable();
            let at = |percent: usize| {
                let time = times.get(times.len() * percent / 100);
                time.map_or(0.0, |time| time.as_secs_f64() * 1000.0)
            };
            println!(
                "{name:<28} {:>6} {:>9.3} {:>9.3}",
                times.len(),
                at(50),
                at(95)
            );
        }
    }
}

/// In one write, so that strace shows it whole.
fn announce(step: &str) {
    let _ = std::io::stderr().write_all(format!("step {step}\n").as_bytes());
}

/// One session with a run that asks, runs a tool and advances, over and over.
struct Driver {
    writer: SqliteWriter,
    generation: Generation,
    steps: u64,
}

impl Driver {
    fn new(writer: SqliteWriter) -> Result<Self> {
        let generation = writer.load(&Target::Session)?.session.generation;
        Ok(Self {
            writer,
            generation,
            steps: 0,
        })
    }

    fn commit(
        &mut self,
        measure: &mut Measure,
        name: &'static str,
        transition: Transition,
    ) -> Result<()> {
        let commit = Commit {
            writer: self.generation,
            at: NOW,
            transition,
        };
        measure.time(name, || self.writer.commit(commit))?;
        Ok(())
    }

    fn start(&mut self, measure: &mut Measure) -> Result<()> {
        let conversation = "chat".parse()?;
        self.commit(
            measure,
            "commit: conversation",
            Transition::CreateConversation { conversation },
        )?;
        let body = Body {
            kind: SubmissionKind::Prompt,
            destination: Destination("scripted".into()),
            input: payload(500),
            attachments: Vec::new(),
        };
        let reset = self.generation.reset();
        let submission = Submission::freeze("prompt".parse()?, "chat".parse()?, reset, body);
        self.commit(
            measure,
            "commit: admit",
            Transition::Admit(Box::new(Admit {
                submission,
                run: "run".parse()?,
                state: payload(2_000),
            })),
        )
    }

    fn step(&mut self, measure: &mut Measure, edits: bool) -> Result<()> {
        let head = Head(self.steps);
        self.steps += 1;
        let number = self.steps;
        self.commit(measure, "commit: begin attempt", Transition::BeginAttempt {
            run: "run".parse()?,
            head,
            destination: Destination("scripted".into()),
            budget: Budget::default(),
        })?;
        let completion = CompletionResponse {
            text: Some("x".repeat(200)),
            reasoning: None,
            tool_calls: vec![ToolCall {
                id: format!("call-{number}"),
                name: "edit_file".into(),
                arguments: serde_json::Value::String("x".repeat(500)),
                argument_diagnostic: None,
                metadata: None,
            }],
            usage: Usage::default(),
        };
        let task: moonkit_lumen::durable::TaskId = format!("t{number}").parse()?;
        let response = Response::new(&completion, || task.clone());
        self.commit(
            measure,
            "commit: record response",
            Transition::RecordAttempt {
                run: "run".parse()?,
                attempt: u32::try_from(number)?,
                outcome: AttemptOutcome::Responded(Responded {
                    response,
                    state: Some(payload(2_000)),
                    added: None,
                }),
            },
        )?;
        let (name, replay) = if edits {
            ("intent: edit (synced)", Replay::Never)
        } else {
            ("intent: read", Replay::Allowed)
        };
        self.commit(measure, name, Transition::IntendTool {
            run: "run".parse()?,
            task,
            intent: Intent {
                effect: format!("e{number}").parse()?,
                action: Action {
                    tool: "edit_file".into(),
                    target: Some("crates/example/src/lib.rs".into()),
                },
                replay,
                evidence: payload(200),
            },
        })?;
        self.commit(measure, "commit: record tool", Transition::RecordTool {
            run: "run".parse()?,
            effect: format!("e{number}").parse()?,
            outcome: ToolOutcome {
                result: ToolResult::Success(payload(500)),
                effect: EffectState::Completed,
            },
        })?;
        self.commit(measure, "commit: advance", Transition::Advance {
            run: "run".parse()?,
            head,
            state: Some(payload(2_000)),
            added: Some(Addition {
                head,
                entries: vec![payload(1_000)],
                log: payload(50),
                steering: Vec::new(),
            }),
        })
    }
}

fn payload(bytes: usize) -> Payload {
    Payload::new(1, vec![b'x'; bytes])
}

fn scope(session: &str) -> Result<SessionScope> {
    let workspace = env::temp_dir().canonicalize()?;
    Ok(SessionScope::new(
        "measure",
        workspace,
        session.parse::<SessionId>()?,
    )?)
}

fn main() -> Result<()> {
    let mut arguments = env::args_os().skip(1);
    let Some(directory) = arguments.next() else {
        return Err("name a directory on the file system to measure".into());
    };
    let name_steps = arguments.next().is_some_and(|mode| mode == "steps");
    let (rounds, steps) = if name_steps {
        (1, 3)
    } else {
        (200, 500)
    };
    let directory = tempfile::tempdir_in(directory)?;
    let store = SqliteStore::new(directory.path().join("sessions"), BootId::current().ok());
    let mut measure = Measure {
        times: BTreeMap::new(),
        name_steps,
    };

    for round in 0..rounds {
        let scope = scope(&format!("s{round}"))?;
        let writer = measure.time("create", || store.create(&scope))?;
        let mut driver = Driver::new(writer)?;
        driver.start(&mut measure)?;
        measure.time("close", || driver.writer.close())?;
        let writer = measure.time("open after close", || store.open(&scope, NOW))?;
        drop(writer);
        let writer = measure.time("open after crash", || store.open(&scope, NOW))?;
        measure.time("view", || store.view(&scope, NOW))?;
        drop(writer);
    }

    let busy = scope("busy")?;
    let mut driver = Driver::new(store.create(&busy)?)?;
    driver.start(&mut measure)?;
    for _ in 0..steps {
        driver.step(&mut measure, true)?;
        driver.step(&mut measure, false)?;
    }
    for _ in 0..steps {
        let mut staged = driver.writer.stage()?;
        staged.write_all(&[7; 100_000])?;
        measure.time("keep 100 kB", || driver.writer.keep(staged))?;
    }
    measure.time("close with attachment", || driver.writer.close())?;
    if name_steps {
        announce("end");
        return Ok(());
    }

    let long = scope("long")?;
    let mut driver = Driver::new(store.create(&long)?)?;
    let mut unmeasured = Measure {
        times: BTreeMap::new(),
        name_steps: false,
    };
    driver.start(&mut unmeasured)?;
    for _ in 0..LONG {
        driver.step(&mut unmeasured, false)?;
    }
    driver.writer.close()?;
    for _ in 0..rounds {
        let writer = measure.time("open 10,000 entries", || store.open(&long, NOW))?;
        measure.time("close 10,000 entries", || writer.close())?;
    }
    measure.report();
    Ok(())
}
