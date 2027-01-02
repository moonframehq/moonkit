//! Plays a driver against a store, one commit at a time.

use {
    super::{Failure, Fixture},
    crate::durable::{
        Action, Addition, Admission, Admit, AttemptOutcome, Body, Budget, Checkpoint, Commit,
        CommitError, Conversation, ConversationId, Destination, Effect, EffectId, EffectState,
        Ending, Entry, Failure as RunFailure, Generation, Head, Intent, Kept, KeptKind, Payload,
        Phase, Rejection, Replay, Reply, Responded, Response, Run, RunId, SessionScope, Store,
        StoreReader, StoreWriter, Submission, SubmissionId, SubmissionKind, Target, TaskId,
        ToolOutcome, ToolResult, Transition, UnixMillis, View,
    },
    moonkit_llm::{CompletionResponse, ToolCall, Usage},
    std::str::FromStr,
};

type Writer<F> = <<F as Fixture>::Store as Store>::Writer;

pub(super) fn id<T: FromStr<Err: Into<Failure>>>(id: &str) -> Result<T, Failure> {
    id.parse().map_err(Into::into)
}

pub(super) fn scope(session: &str) -> Result<SessionScope, Failure> {
    let root = if cfg!(windows) {
        r"C:\workspace"
    } else {
        "/workspace"
    };
    Ok(SessionScope::new("test", root, id(session)?)?)
}

pub(super) fn bytes(text: &str) -> Payload {
    Payload::new(1, text)
}

pub(super) fn body(text: &str) -> Body {
    Body {
        kind: SubmissionKind::Prompt,
        destination: Destination("scripted".into()),
        input: bytes(text),
        attachments: Vec::new(),
    }
}

pub(super) const USAGE: Usage = Usage {
    input_tokens: 10,
    output_tokens: 5,
    cache_read_tokens: 2,
    cache_write_tokens: 1,
};

/// A response calling one tool for each id.
pub(super) fn response(tasks: &[&str]) -> Result<Response, Failure> {
    let mut ids = Vec::new();
    let mut tool_calls = Vec::new();
    for task in tasks {
        ids.push(id::<TaskId>(task)?);
        tool_calls.push(ToolCall {
            id: format!("call-{task}"),
            name: "tool".into(),
            arguments: serde_json::Value::Null,
            argument_diagnostic: None,
            metadata: None,
        });
    }
    let completion = CompletionResponse {
        text: Some("text".into()),
        reasoning: None,
        tool_calls,
        usage: USAGE,
    };
    let mut ids = ids.into_iter();
    Ok(Response::new(&completion, || {
        ids.next().unwrap_or_else(TaskId::random)
    }))
}

pub(super) fn accepted(tasks: &[&str]) -> Result<Responded, Failure> {
    Ok(Responded {
        response: response(tasks)?,
        state: (!tasks.is_empty()).then(|| bytes("response taken")),
        added: None,
    })
}

pub(super) fn intent(effect: &str, replay: Replay) -> Result<Intent, Failure> {
    Ok(Intent {
        effect: id(effect)?,
        action: Action {
            tool: "edit_file".into(),
            target: Some(format!("{effect}.rs")),
        },
        replay,
        evidence: bytes("before and after"),
    })
}

pub(super) fn success(effect: EffectState) -> ToolOutcome {
    ToolOutcome {
        result: ToolResult::Success(bytes("ok")),
        effect,
    }
}

pub(super) fn failure(effect: EffectState) -> ToolOutcome {
    ToolOutcome {
        result: ToolResult::Failure(bytes("timed out")),
        effect,
    }
}

pub(super) fn done() -> ToolResult {
    ToolResult::Success(bytes("found done"))
}

#[derive(Debug, Default, PartialEq)]
struct Saved {
    conversations: Vec<Conversation>,
    log: Vec<Entry>,
    checkpoint: Option<Checkpoint>,
    kept: Vec<Kept>,
    evidence: Option<Payload>,
}

/// A fixture with the writer of one session, holding conversation `chat`.
pub(super) struct Script<F: Fixture> {
    /// Before the fixture, so it is dropped first.
    writer: Option<Writer<F>>,
    pub fixture: F,
    pub scope: SessionScope,
    pub now: UnixMillis,
}

impl<F: Fixture> Script<F> {
    pub fn new(fixture: F) -> Result<Self, Failure> {
        let scope = scope("session")?;
        let writer = fixture.store().create(&scope)?;
        let mut script = Self {
            writer: Some(writer),
            fixture,
            scope,
            now: UnixMillis(1_000),
        };
        script.commit(Transition::CreateConversation {
            conversation: id("chat")?,
        })?;
        Ok(script)
    }

    pub fn writer(&mut self) -> Result<&mut Writer<F>, Failure> {
        self.writer
            .as_mut()
            .ok_or_else(|| "no writer is open".into())
    }

    /// Kills the worker.
    pub fn kill(&mut self) {
        self.writer = None;
    }

    /// Kills the worker, if there is one, and starts another.
    pub fn restart(&mut self) -> Result<(), Failure> {
        self.writer = None;
        let store = self.fixture.store();
        self.writer = Some(store.open(&self.scope, self.now)?);
        Ok(())
    }

    /// Ends the worker in good order and starts another.
    pub fn exit_and_reopen(&mut self) -> Result<(), Failure> {
        if let Some(writer) = self.writer.take() {
            writer.close()?;
        }
        self.restart()
    }

    pub fn mark(&self) -> F::Mark {
        self.fixture.mark(&self.scope)
    }

    /// Cuts the power, losing what was not synced since `mark`.
    pub fn reset_to(&mut self, mark: F::Mark) -> Result<(), Failure> {
        self.writer = None;
        self.fixture.hard_reset(&self.scope, mark);
        self.restart()
    }

    pub fn generation(&mut self) -> Result<Generation, Failure> {
        Ok(self.load(&Target::Session)?.session.generation)
    }

    pub fn load(&mut self, target: &Target) -> Result<View, Failure> {
        Ok(self.writer()?.load(target)?)
    }

    pub fn prepare(&mut self, transition: Transition) -> Result<Commit, Failure> {
        Ok(Commit {
            writer: self.generation()?,
            at: self.now,
            transition,
        })
    }

    /// Commits, and checks that the sequence moved by one or not at all.
    pub fn commit(&mut self, transition: Transition) -> Result<Reply, Failure> {
        let before = self.load(&Target::Session)?.session.commits;
        let commit = self.prepare(transition)?;
        let committed = self.writer()?.commit(commit)?;
        let after = self.load(&Target::Session)?.session.commits;
        assert_eq!(
            committed.sequence, after,
            "the sequence must be the saved one"
        );
        assert!(after == before || after == before + 1);
        Ok(committed.reply)
    }

    /// Commits what must be refused, and checks that nothing changed.
    pub fn refused(&mut self, transition: Transition) -> Result<Rejection, Failure> {
        let commit = self.prepare(transition)?;
        self.refused_commit(commit)
    }

    pub fn refused_commit(&mut self, commit: Commit) -> Result<Rejection, Failure> {
        let target = commit.transition.target();
        let before = (self.load(&target)?, self.saved(&target)?);
        let result = self.writer()?.commit(commit);
        let after = (self.load(&target)?, self.saved(&target)?);
        assert_eq!(before, after, "a refused commit must write nothing");
        match result {
            Err(CommitError::Rejected(rejection)) => Ok(rejection),
            Err(CommitError::JournalFull) => Err("the journal is full".into()),
            Err(CommitError::Storage(error)) => Err(error.into()),
            Ok(committed) => Err(format!("accepted: {committed:?}").into()),
        }
    }

    /// What [`StoreReader::load`] leaves out of `target`.
    fn saved(&mut self, target: &Target) -> Result<Saved, Failure> {
        let mut saved = Saved {
            conversations: self.writer()?.conversations()?,
            log: self.log()?,
            ..Saved::default()
        };
        if let Target::Effect { effect, .. } = target {
            saved.evidence = self.writer()?.evidence(effect)?;
        }
        if let Target::Run(run) | Target::Effect { run, .. } = target {
            saved.checkpoint = self.writer()?.checkpoint(run)?;
            saved.kept = self.writer()?.kept(run)?;
            saved.kept.sort_by(|a, b| a.header.task.cmp(&b.header.task));
        }
        Ok(saved)
    }

    /// Every entry of the conversation, which must be at their own places.
    pub fn log(&mut self) -> Result<Vec<Entry>, Failure> {
        let chat = id("chat")?;
        let entries = self.writer()?.entries(&chat, Head::default(), usize::MAX)?;
        for (index, entry) in entries.iter().enumerate() {
            assert_eq!(entry.header.head, Head::default().after(index + 1));
            assert_eq!(entry.header.conversation, chat);
        }
        Ok(entries)
    }

    /// The text of each entry of the log.
    pub fn logged(&mut self) -> Result<Vec<String>, Failure> {
        let entries = self.log()?.into_iter();
        let texts = entries.map(|entry| String::from_utf8(entry.history.bytes));
        Ok(texts.collect::<Result<_, _>>()?)
    }

    /// What is kept about each call of `run`, by task.
    pub fn kept(&mut self, run: &str) -> Result<Vec<(String, KeptKind, Payload)>, Failure> {
        let run = id(run)?;
        let mut kept = Vec::new();
        for record in self.writer()?.kept(&run)? {
            assert_eq!(record.header.run, run);
            let task = record.header.task.to_string();
            kept.push((task, record.header.kind, record.payload));
        }
        kept.sort_by(|a, b| a.0.cmp(&b.0));
        Ok(kept)
    }

    pub fn submission(&mut self, name: &str, text: &str) -> Result<Submission, Failure> {
        let reset = self.generation()?.reset();
        Ok(Submission::freeze(
            id(name)?,
            id("chat")?,
            reset,
            body(text),
        ))
    }

    pub fn admit(&mut self, submission: &Submission, run: &str) -> Result<Admission, Failure> {
        let reply = self.commit(admission(submission, run)?)?;
        let Reply::Admission(admission) = reply else {
            return Err(format!("not an admission: {reply:?}").into());
        };
        Ok(admission)
    }

    /// Admits prompt `p-RUN` as `run`.
    pub fn start(&mut self, run: &str) -> Result<Submission, Failure> {
        let submission = self.submission(&format!("p-{run}"), run)?;
        let admitted = self.admit(&submission, run)?;
        assert_eq!(admitted, Admission::Admitted { run: id(run)? });
        Ok(submission)
    }

    pub fn head(&mut self, run: &str) -> Result<Head, Failure> {
        Ok(self.run(run)?.head)
    }

    pub fn run(&mut self, run: &str) -> Result<Run, Failure> {
        let view = self.load(&Target::Run(id(run)?))?;
        view.run.ok_or_else(|| "the run is missing".into())
    }

    pub fn phase(&mut self, run: &str) -> Result<Phase, Failure> {
        Ok(self.run(run)?.phase)
    }

    pub fn effects(&mut self) -> Result<Vec<Effect>, Failure> {
        let mut effects = self.load(&Target::Session)?.effects;
        effects.sort_by(|a, b| a.id.cmp(&b.id));
        Ok(effects)
    }

    pub fn open_effects(&mut self) -> Result<Vec<EffectId>, Failure> {
        Ok(self.effects()?.into_iter().map(|e| e.id).collect())
    }

    pub fn ask(&mut self, run: &str) -> Result<u32, Failure> {
        let begin = begin(run, self.head(run)?)?;
        let reply = self.commit(begin)?;
        let Reply::Attempt(number) = reply else {
            return Err(format!("not an attempt: {reply:?}").into());
        };
        Ok(number)
    }

    /// One model request whose response calls a tool for each of `tasks`.
    pub fn respond(&mut self, run: &str, tasks: &[&str]) -> Result<(), Failure> {
        let attempt = self.ask(run)?;
        self.commit(responded(run, attempt, tasks)?)?;
        Ok(())
    }

    /// Starts `run` with a batch of `tasks` ready to dispatch.
    pub fn with_batch(fixture: F, run: &str, tasks: &[&str]) -> Result<Self, Failure> {
        let mut script = Self::new(fixture)?;
        script.start(run)?;
        script.respond(run, tasks)?;
        Ok(script)
    }

    pub fn finish(&mut self, run: &str, answer: &str) -> Result<Reply, Failure> {
        let finish = completed(run, self.head(run)?, answer, None)?;
        self.commit(finish)
    }

    /// Takes `run` from admission to its answer.
    pub fn answer(&mut self, run: &str, until: Option<UnixMillis>) -> Result<Submission, Failure> {
        let submission = self.start(run)?;
        self.respond(run, &[])?;
        let finish = completed(run, self.head(run)?, "answer", until)?;
        self.commit(finish)?;
        Ok(submission)
    }
}

pub(super) fn admission(submission: &Submission, run: &str) -> Result<Transition, Failure> {
    Ok(Transition::Admit(Box::new(Admit {
        submission: submission.clone(),
        run: id(run)?,
        state: bytes("first state"),
    })))
}

pub(super) fn begin(run: &str, head: Head) -> Result<Transition, Failure> {
    Ok(Transition::BeginAttempt {
        run: id(run)?,
        head,
        destination: Destination("scripted".into()),
        budget: Budget::default(),
    })
}

pub(super) fn responded(run: &str, attempt: u32, tasks: &[&str]) -> Result<Transition, Failure> {
    Ok(Transition::RecordAttempt {
        run: id(run)?,
        attempt,
        outcome: AttemptOutcome::Responded(accepted(tasks)?),
    })
}

pub(super) fn intend(
    run: &str,
    task: &str,
    effect: &str,
    replay: Replay,
) -> Result<Transition, Failure> {
    Ok(Transition::IntendTool {
        run: id(run)?,
        task: id(task)?,
        intent: intent(effect, replay)?,
    })
}

pub(super) fn record(run: &str, effect: &str, outcome: ToolOutcome) -> Result<Transition, Failure> {
    Ok(Transition::RecordTool {
        run: id(run)?,
        effect: id(effect)?,
        outcome,
    })
}

pub(super) fn advance(run: &str, head: Head) -> Result<Transition, Failure> {
    Ok(Transition::Advance {
        run: id(run)?,
        head,
        state: Some(bytes("next state")),
        added: Some(Addition {
            steering: vec![id("steer")?],
            ..addition(head, "batch")
        }),
    })
}

pub(super) fn completed(
    run: &str,
    head: Head,
    answer: &str,
    until: Option<UnixMillis>,
) -> Result<Transition, Failure> {
    Ok(Transition::Finish {
        run: id(run)?,
        ending: Ending::Completed {
            answer: bytes(answer),
            until,
            added: Some(addition(head, answer)),
        },
    })
}

/// One entry after `head`.
pub(super) fn addition(head: Head, entry: &str) -> Addition {
    additions(head, &[entry])
}

pub(super) fn additions(head: Head, entries: &[&str]) -> Addition {
    Addition {
        head,
        entries: entries.iter().map(|entry| bytes(entry)).collect(),
        log: bytes(&format!("log of {}", head.after(entries.len()).0)),
        steering: Vec::new(),
    }
}

/// Ends a stopped run, with `added` for the log.
pub(super) fn cancelled(run: &str, added: Option<Addition>) -> Result<Transition, Failure> {
    Ok(Transition::Finish {
        run: id(run)?,
        ending: Ending::Cancelled { added },
    })
}

pub(super) fn failed(run: &str, added: Option<Addition>) -> Result<Transition, Failure> {
    Ok(Transition::Finish {
        run: id(run)?,
        ending: Ending::Failed {
            failure: RunFailure::Internal,
            added,
        },
    })
}

pub(super) fn stop(run: &str) -> Result<Transition, Failure> {
    Ok(Transition::Stop { run: id(run)? })
}

pub(super) fn submission_target(name: &str) -> Result<Target, Failure> {
    Ok(Target::Submission {
        conversation: id::<ConversationId>("chat")?,
        submission: id::<SubmissionId>(name)?,
        run: None::<RunId>,
        contents: Vec::new(),
    })
}
