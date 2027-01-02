use {
    super::{
        Failure, Fixture, Outcome,
        script::{
            Script, USAGE, addition, admission, advance, begin, bytes, cancelled, completed, done,
            failed, failure, id, intend, record, responded, stop, submission_target, success,
        },
    },
    crate::durable::{
        Admission, ConversationState, Draining, EffectState, Ending, Evidence,
        Failure as RunFailure, Finding, Head, HoldReason, KeptKind, Outcome as Ended, Phase,
        PhaseKind, QueueId, ReceiptState, Rejection, Replay, Reply, Resume, SessionStatus, Stopped,
        StoreReader, Target, Task, Terminal, Told, Transition, UnixMillis, Wait, WaitOn, WakeCause,
    },
    moonkit_llm::Usage,
};

const CANCELLING: Reply = Reply::Stop(Stopped::Cancelling);

/// The calls of a run that is going, parked or stopped.
fn batch<F: Fixture>(script: &mut Script<F>, run: &str) -> Result<Vec<Task>, Failure> {
    let phase = script.phase(run)?;
    let (Phase::Responded(response)
    | Phase::Parked {
        resume: Resume::Responded(response),
        ..
    }
    | Phase::Cancelling {
        work: Draining::Batch(response),
        ..
    }) = phase
    else {
        return Err(format!("no batch in {phase:?}").into());
    };
    Ok(response.tasks().to_vec())
}

fn told(tasks: &[Task]) -> Vec<Told> {
    tasks.iter().map(|task| task.told(&[])).collect()
}

fn slot<F: Fixture>(script: &mut Script<F>) -> Result<ConversationState, Failure> {
    let chat = script.load(&Target::Conversation(id("chat")?))?;
    Ok(chat.conversation.ok_or("no conversation")?.state)
}

fn ended<F: Fixture>(script: &mut Script<F>, name: &str) -> Result<Option<Ended>, Failure> {
    let receipt = script.load(&submission_target(name)?)?.receipt;
    Ok(match receipt.ok_or("no receipt")?.state {
        ReceiptState::Active => None,
        ReceiptState::Settled(outcome) => Some(outcome),
    })
}

fn park(run: &str, head: Head, on: WaitOn, until: Option<i64>) -> Result<Transition, Failure> {
    Ok(Transition::Park {
        run: id(run)?,
        head,
        wait: Wait {
            on,
            expires_at: until.map(UnixMillis),
        },
        state: bytes("parked"),
    })
}

fn wake(run: &str, head: Head, cause: WakeCause) -> Result<Transition, Failure> {
    Ok(Transition::Wake {
        run: id(run)?,
        head,
        cause,
        state: bytes("woken"),
    })
}

pub(super) fn a_run_goes_through_every_step_across_restarts<F: Fixture>(fixture: F) -> Outcome {
    let mut script = Script::new(fixture)?;
    let submission = script.start("one")?;
    script.restart()?;
    script.respond("one", &["a"])?;
    script.restart()?;
    script.commit(intend("one", "a", "e1", Replay::Never)?)?;
    script.commit(record("one", "e1", success(EffectState::Completed))?)?;
    script.restart()?;
    let reply = script.commit(advance("one", Head(0))?)?;
    assert_eq!(reply, Reply::Advanced(Head(1)));
    script.exit_and_reopen()?;

    let checkpoint = script.writer()?.checkpoint(&id("one")?)?;
    let checkpoint = checkpoint.ok_or("no checkpoint")?;
    assert_eq!(checkpoint.header.head, Head(1));
    assert_eq!(checkpoint.state, bytes("next state"));
    assert_eq!(script.ask("one")?, 2, "attempts count over the whole run");
    script.commit(responded("one", 2, &[])?)?;
    script.finish("one", "answer")?;
    script.restart()?;

    assert_eq!(script.logged()?, ["batch", "answer"]);
    let entries = script.log()?;
    let steering = entries.first().map(|e| e.header.steering.clone());
    assert_eq!(steering, Some(vec![id::<QueueId>("steer")?]));
    let free = ConversationState::Live {
        head: Head(2),
        active: None,
        log: Some(bytes("log of 2")),
    };
    assert_eq!(slot(&mut script)?, free);
    let Admission::Settled { run, .. } = script.admit(&submission, "again")? else {
        return Err("a lost acknowledgement must find its answer".into());
    };
    assert_eq!(run, id("one")?);
    let over = Rejection::RunFinished {
        terminal: Terminal::Completed,
    };
    assert_eq!(script.refused(begin("one", Head(2))?)?, over);
    Ok(())
}

pub(super) fn usage_counts_once<F: Fixture>(fixture: F) -> Outcome {
    let mut script = Script::new(fixture)?;
    script.start("one")?;
    script.respond("one", &["a"])?;
    let repeated = responded("one", 1, &["a"])?;
    let unknown = Rejection::UnknownAttempt { attempt: 1 };
    assert_eq!(script.refused(repeated.clone())?, unknown);
    script.restart()?;
    assert_eq!(script.refused(repeated)?, unknown);
    assert_eq!(script.run("one")?.usage, USAGE);

    script.commit(Transition::RefuseTool {
        run: id("one")?,
        task: id("a")?,
        result: failure(EffectState::NotDispatched).result,
    })?;
    script.commit(advance("one", Head(0))?)?;
    script.respond("one", &[])?;
    script.finish("one", "answer")?;
    assert_eq!(script.run("one")?.usage, USAGE.saturating_add(&USAGE));
    Ok(())
}

pub(super) fn completion_before_stop_wins<F: Fixture>(fixture: F) -> Outcome {
    let mut script = Script::new(fixture)?;
    script.answer("one", None)?;
    let completed = Reply::Stop(Stopped::Finished(Terminal::Completed));
    assert_eq!(script.commit(stop("one")?)?, completed);
    script.restart()?;
    assert_eq!(script.commit(stop("one")?)?, completed);
    assert!(matches!(
        ended(&mut script, "p-one")?,
        Some(Ended::Completed(_))
    ));
    Ok(())
}

pub(super) fn stop_before_completion_wins<F: Fixture>(fixture: F) -> Outcome {
    let mut script = Script::with_batch(fixture, "one", &[])?;
    assert_eq!(script.commit(stop("one")?)?, CANCELLING);
    assert_eq!(script.commit(stop("one")?)?, CANCELLING);
    let finish = completed("one", Head(0), "answer", None)?;
    assert_eq!(script.refused(finish)?, Rejection::Cancelling);
    let fail = failed("one", None)?;
    let forward = [begin("one", Head(0))?, advance("one", Head(0))?, fail];
    for transition in forward {
        assert_eq!(script.refused(transition)?, Rejection::Cancelling);
    }
    // It keeps the slot until it has drained.
    let next = script.submission("p-two", "two")?;
    let busy = Rejection::ConversationBusy { active: id("one")? };
    assert_eq!(script.refused(admission(&next, "two")?)?, busy);
    script.commit(cancelled("one", None)?)?;
    assert_eq!(ended(&mut script, "p-one")?, Some(Ended::Cancelled));
    let over = Rejection::RunFinished {
        terminal: Terminal::Cancelled,
    };
    assert_eq!(script.refused(cancelled("one", None)?)?, over);
    assert!(script.log()?.is_empty(), "there was no batch to tell of");
    script.admit(&next, "two")?;
    Ok(())
}

pub(super) fn a_stop_survives_a_restart_during_cleanup<F: Fixture>(fixture: F) -> Outcome {
    let mut script = Script::with_batch(fixture, "one", &["a", "b"])?;
    script.commit(intend("one", "a", "e1", Replay::Never)?)?;
    script.commit(intend("one", "b", "e2", Replay::Allowed)?)?;
    script.commit(stop("one")?)?;
    script.restart()?;
    assert_eq!(script.phase("one")?.kind(), PhaseKind::Cancelling);
    let late = intend("one", "a", "e3", Replay::Never)?;
    assert_eq!(script.refused(late)?, Rejection::Cancelling);
    let untold = Rejection::HistoryMissing {
        tasks: vec![id("a")?, id("b")?],
    };
    assert_eq!(script.refused(cancelled("one", None)?)?, untold);
    for task in batch(&mut script, "one")? {
        assert_eq!(task.told(&[]), Told::Unknown);
    }
    let entry = Some(addition(Head(0), "both are unknown"));
    script.commit(cancelled("one", entry)?)?;
    // The read is forgotten. The edit is kept for review.
    assert_eq!(script.open_effects()?, [id("e1")?]);
    Ok(())
}

pub(super) fn late_results_after_stop_only_reconcile<F: Fixture>(fixture: F) -> Outcome {
    let mut script = Script::with_batch(fixture, "one", &["a", "b"])?;
    script.commit(intend("one", "a", "e1", Replay::Never)?)?;
    script.commit(intend("one", "b", "e2", Replay::Never)?)?;
    script.commit(stop("one")?)?;
    let running = script.refused(cancelled("one", None)?)?;
    assert!(matches!(running, Rejection::EffectInFlight { .. }));
    script.commit(record("one", "e1", success(EffectState::Completed))?)?;
    script.commit(record("one", "e2", failure(EffectState::Uncertain))?)?;
    let entry = Some(addition(Head(0), "one ran, one is unknown"));
    script.commit(cancelled("one", entry)?)?;
    assert_eq!(script.open_effects()?, [id("e2")?]);
    script.commit(Transition::ResolveEffect {
        run: id("one")?,
        effect: id("e2")?,
        finding: Finding::NotDone,
        by: Evidence::Lookup,
    })?;
    assert_eq!(ended(&mut script, "p-one")?, Some(Ended::Cancelled));

    script.start("two")?;
    assert_eq!(script.run("two")?.usage, Usage::default());
    script.ask("two")?;
    script.commit(stop("two")?)?;
    let running = Rejection::AttemptInFlight { attempt: 1 };
    assert_eq!(script.refused(cancelled("two", None)?)?, running);
    script.commit(responded("two", 1, &["c"])?)?;
    let again = responded("two", 1, &["c"])?;
    let unknown = Rejection::UnknownAttempt { attempt: 1 };
    assert_eq!(script.refused(again)?, unknown);
    let run = script.run("two")?;
    assert_eq!(run.usage, USAGE);
    assert_eq!(run.phase.kind(), PhaseKind::Cancelling);
    script.commit(cancelled("two", None)?)?;
    Ok(())
}

pub(super) fn a_parked_run_keeps_its_slot_from_a_queued_prompt<F: Fixture>(fixture: F) -> Outcome {
    let mut script = Script::new(fixture)?;
    script.start("one")?;
    let signal = WaitOn::Signal(id("ci-42")?);
    script.commit(park("one", Head(0), signal.clone(), None)?)?;
    script.exit_and_reopen()?;

    let queued = script.submission("p-two", "two")?;
    let busy = Rejection::ConversationBusy { active: id("one")? };
    assert_eq!(script.refused(admission(&queued, "two")?)?, busy);
    let parked = Rejection::WrongPhase {
        found: PhaseKind::Parked,
    };
    assert_eq!(script.refused(begin("one", Head(0))?)?, parked);

    let other = WakeCause::Arrived(WaitOn::Signal(id("ci-41")?));
    let wrong = wake("one", Head(0), other)?;
    assert_eq!(script.refused(wrong)?, Rejection::WrongCause);
    let arrived = wake("one", Head(0), WakeCause::Arrived(signal))?;
    script.commit(arrived.clone())?;
    let ready = Rejection::WrongPhase {
        found: PhaseKind::Ready,
    };
    assert_eq!(script.refused(arrived)?, ready, "a signal wakes once");
    let checkpoint = script.writer()?.checkpoint(&id("one")?)?;
    assert_eq!(checkpoint.map(|c| c.state), Some(bytes("woken")));

    assert_eq!(script.refused(admission(&queued, "two")?)?, busy);
    script.respond("one", &[])?;
    script.finish("one", "answer")?;
    script.admit(&queued, "two")?;
    Ok(())
}

pub(super) fn a_stopped_run_keeps_the_calls_that_ran<F: Fixture>(fixture: F) -> Outcome {
    let mut script = Script::with_batch(fixture, "one", &["a", "b", "c"])?;
    script.commit(intend("one", "a", "e1", Replay::Never)?)?;
    script.commit(record("one", "e1", success(EffectState::Completed))?)?;
    script.commit(intend("one", "b", "e2", Replay::Never)?)?;
    script.commit(stop("one")?)?;
    // The second was still running. The third must not start.
    script.commit(record("one", "e2", failure(EffectState::Completed))?)?;
    let start = intend("one", "c", "e3", Replay::Never)?;
    assert_eq!(script.refused(start)?, Rejection::Cancelling);
    script.restart()?;

    let tasks = batch(&mut script, "one")?;
    let expected = [Told::Result, Told::Result, Told::NotRun];
    assert_eq!(told(&tasks), expected);

    let untold = Rejection::HistoryMissing {
        tasks: vec![id("a")?, id("b")?, id("c")?],
    };
    assert_eq!(script.refused(cancelled("one", None)?)?, untold);
    let moved = Rejection::HeadChanged {
        expected: Head(7),
        actual: Head(0),
    };
    let elsewhere = Some(addition(Head(7), "batch"));
    assert_eq!(script.refused(cancelled("one", elsewhere)?)?, moved);
    let entry = Some(addition(Head(0), "batch"));
    script.commit(cancelled("one", entry)?)?;
    assert_eq!(ended(&mut script, "p-one")?, Some(Ended::Cancelled));
    ensure_added(&mut script)
}

/// The run is over, and its one entry is where the next run starts.
fn ensure_added<F: Fixture>(script: &mut Script<F>) -> Outcome {
    let free = ConversationState::Live {
        head: Head(1),
        active: None,
        log: Some(bytes("log of 1")),
    };
    assert_eq!(slot(script)?, free);
    assert_eq!(script.logged()?, ["batch"]);
    script.start("next")?;
    assert_eq!(script.head("next")?, Head(1));
    Ok(())
}

pub(super) fn a_stopped_parked_run_keeps_its_batch<F: Fixture>(fixture: F) -> Outcome {
    let mut script = Script::with_batch(fixture, "one", &["a", "b"])?;
    script.commit(intend("one", "a", "e1", Replay::Never)?)?;
    script.commit(record("one", "e1", success(EffectState::Completed))?)?;
    script.commit(park("one", Head(0), WaitOn::Approval(id("b")?), None)?)?;
    script.commit(stop("one")?)?;
    let tasks = batch(&mut script, "one")?;
    assert_eq!(told(&tasks), [Told::Result, Told::NotRun]);
    let untold = Rejection::HistoryMissing {
        tasks: vec![id("a")?, id("b")?],
    };
    assert_eq!(script.refused(cancelled("one", None)?)?, untold);
    let entry = Some(addition(Head(0), "batch"));
    script.commit(cancelled("one", entry)?)?;
    ensure_added(&mut script)
}

pub(super) fn a_failed_run_keeps_the_calls_that_ran<F: Fixture>(fixture: F) -> Outcome {
    let mut script = Script::with_batch(fixture, "one", &["a", "b"])?;
    script.commit(intend("one", "a", "e1", Replay::Never)?)?;
    script.commit(record("one", "e1", success(EffectState::Completed))?)?;
    let untold = Rejection::HistoryMissing {
        tasks: vec![id("a")?, id("b")?],
    };
    assert_eq!(script.refused(failed("one", None)?)?, untold);
    let moved = Rejection::HeadChanged {
        expected: Head(7),
        actual: Head(0),
    };
    let elsewhere = Some(addition(Head(7), "batch"));
    assert_eq!(script.refused(failed("one", elsewhere)?)?, moved);
    script.commit(failed("one", Some(addition(Head(0), "batch")))?)?;
    ensure_added(&mut script)
}

/// What was found out during cleanup still reaches history.
pub(super) fn a_finding_after_stop_reaches_its_call<F: Fixture>(fixture: F) -> Outcome {
    let mut script = Script::with_batch(fixture, "one", &["a", "b"])?;
    script.commit(intend("one", "a", "e1", Replay::Never)?)?;
    script.commit(intend("one", "b", "e2", Replay::Never)?)?;
    script.commit(record("one", "e1", failure(EffectState::Uncertain))?)?;
    script.commit(stop("one")?)?;
    script.restart()?;
    let tasks = batch(&mut script, "one")?;
    assert_eq!(told(&tasks), [Told::Unknown, Told::Unknown]);
    let findings = [
        ("e1", Finding::Done { result: done() }),
        ("e2", Finding::NotDone),
    ];
    for (effect, finding) in findings {
        script.commit(Transition::ResolveEffect {
            run: id("one")?,
            effect: id(effect)?,
            finding,
            by: Evidence::Person,
        })?;
    }
    let tasks = batch(&mut script, "one")?;
    assert_eq!(told(&tasks), [Told::Result, Told::NotRun]);
    let found = script.kept("one")?.into_iter().next();
    let expected = (String::from("a"), KeptKind::Success, bytes("found done"));
    assert_eq!(found, Some(expected));
    Ok(())
}

pub(super) fn a_run_parks_only_once_nothing_runs<F: Fixture>(fixture: F) -> Outcome {
    let mut script = Script::with_batch(fixture, "one", &["a", "b"])?;
    script.commit(intend("one", "a", "e1", Replay::Never)?)?;
    let wait = park("one", Head(0), WaitOn::Approval(id("b")?), None)?;
    let running = Rejection::EffectInFlight { effect: id("e1")? };
    assert_eq!(script.refused(wait.clone())?, running);
    script.commit(record("one", "e1", success(EffectState::Completed))?)?;
    script.commit(wait)?;
    Ok(())
}

pub(super) fn a_wait_expires_once<F: Fixture>(fixture: F) -> Outcome {
    let mut script = Script::with_batch(fixture, "one", &["a"])?;
    let approval = WaitOn::Approval(id("a")?);
    script.commit(park("one", Head(0), approval.clone(), Some(2_000))?)?;
    let expire = wake("one", Head(0), WakeCause::Expired)?;
    let early = Rejection::NotExpired {
        expires_at: Some(UnixMillis(2_000)),
    };
    assert_eq!(script.refused(expire.clone())?, early);
    script.now = UnixMillis(2_000);
    script.restart()?;
    let answer = wake("one", Head(0), WakeCause::Arrived(approval))?;
    let late = Rejection::WaitExpired {
        at: UnixMillis(2_000),
    };
    assert_eq!(script.refused(answer)?, late);
    script.commit(expire)?;
    // The batch is as it was.
    script.commit(intend("one", "a", "e1", Replay::Never)?)?;
    Ok(())
}

pub(super) fn a_changed_head_stops_the_run<F: Fixture>(fixture: F) -> Outcome {
    let mut script = Script::new(fixture)?;
    script.start("one")?;
    script.respond("one", &[])?;
    script.commit(advance("one", Head(0))?)?;
    let moved = Rejection::HeadChanged {
        expected: Head(0),
        actual: Head(1),
    };
    assert_eq!(script.refused(begin("one", Head(0))?)?, moved);
    let signal = WaitOn::Signal(id("ci")?);
    script.commit(park("one", Head(1), signal.clone(), None)?)?;
    let stale = wake("one", Head(0), WakeCause::Arrived(signal))?;
    assert_eq!(script.refused(stale.clone())?, moved);

    let reason = HoldReason::HeadChanged;
    script.commit(Transition::Hold { reason })?;
    script.restart()?;
    assert_eq!(script.refused(stale)?, Rejection::Held { reason });
    Ok(())
}

/// Refusing would keep the slot forever, so a person looks instead.
pub(super) fn an_unreadable_batch_ends_and_holds_the_session<F: Fixture>(fixture: F) -> Outcome {
    let failure = RunFailure::Internal;
    let mut script = Script::new(fixture)?;
    for (run, effect, stopped, expected) in [
        ("one", "e1", false, Ended::Failed(failure)),
        ("two", "e2", true, Ended::Cancelled),
    ] {
        script.start(run)?;
        let task = format!("task-{run}");
        script.respond(run, &[&task])?;
        script.commit(intend(run, &task, effect, Replay::Never)?)?;
        let end = Transition::Finish {
            run: id(run)?,
            ending: Ending::Unreadable { failure },
        };
        let running = Rejection::EffectInFlight {
            effect: id(effect)?,
        };
        assert_eq!(script.refused(end.clone())?, running);
        script.commit(record(run, effect, success(EffectState::Completed))?)?;
        if stopped {
            script.commit(stop(run)?)?;
        }
        script.commit(end)?;
        assert_eq!(ended(&mut script, &format!("p-{run}"))?, Some(expected));
        let status = script.load(&Target::Session)?.session.status;
        let held = SessionStatus::Held {
            reason: HoldReason::Records,
            since: script.now,
        };
        assert_eq!(status, held);
        assert!(script.log()?.is_empty());
        assert!(script.kept(run)?.is_empty());
        script.commit(Transition::Release)?;
    }
    script.commit(Transition::DeleteConversation {
        conversation: id("chat")?,
    })?;
    Ok(())
}
