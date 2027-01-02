use {
    super::{
        Fixture, Outcome,
        effects::is_uncertain,
        script::{
            Script, addition, admission, advance, begin, bytes, cancelled, completed, done, failed,
            id, intend, record, stop, success,
        },
    },
    crate::durable::{
        Admission, AttemptFinding, EffectState, Evidence, Finding, Head, HoldReason, OpenError,
        Phase, Rejection, Replay, SessionStatus, Store, StoreReader, Target, TaskState, Told,
        Transition, Wait, WaitOn, WakeCause,
    },
};

const HELD: Rejection = Rejection::Held {
    reason: HoldReason::MayHaveLostCommits,
};

fn resolve(effect: &str, finding: Finding) -> Result<Transition, super::Failure> {
    Ok(Transition::ResolveEffect {
        run: id("one")?,
        effect: id(effect)?,
        finding,
        by: Evidence::Person,
    })
}

pub(super) fn a_reset_holds_the_session_until_release<F: Fixture>(fixture: F) -> Outcome {
    let mut script = Script::new(fixture)?;
    let answered = script.answer("zero", None)?;
    script.start("one")?;
    let mark = script.mark();
    script.reset_to(mark)?;

    let head = script.head("one")?;
    assert_eq!(script.refused(begin("one", head)?)?, HELD);
    let prompt = script.submission("p-two", "two")?;
    assert_eq!(script.refused(admission(&prompt, "two")?)?, HELD);
    // A receipt that survived still answers.
    let Admission::Settled { .. } = script.admit(&answered, "again")? else {
        return Err("the receipt must answer".into());
    };
    // Neither another worker nor an orderly exit counts as a review.
    script.exit_and_reopen()?;
    assert_eq!(script.refused(begin("one", head)?)?, HELD);
    // Stop is always taken.
    script.commit(stop("one")?)?;
    script.commit(cancelled("one", None)?)?;

    script.commit(Transition::Release)?;
    script.restart()?;
    script.start("two")?;
    Ok(())
}

pub(super) fn a_second_reset_holds_again<F: Fixture>(fixture: F) -> Outcome {
    let mut script = Script::new(fixture)?;
    let first = script.generation()?;
    let mark = script.mark();
    script.reset_to(mark)?;
    let second = script.generation()?;
    assert_ne!(first.reset(), second.reset());
    let mark = script.mark();
    script.commit(Transition::Release)?;
    script.reset_to(mark)?;
    assert_ne!(second.reset(), script.generation()?.reset());
    let status = script.load(&Target::Session)?.session.status;
    assert!(matches!(status, SessionStatus::Held { .. }));
    Ok(())
}

pub(super) fn a_delayed_retry_is_unknown_before_and_after_review<F: Fixture>(
    fixture: F,
) -> Outcome {
    let mut script = Script::new(fixture)?;
    let mark = script.mark();
    let lost = script.answer("one", None)?;
    script.reset_to(mark)?;
    let unknown = Rejection::ReceiptUnknown;
    assert_eq!(script.refused(admission(&lost, "one")?)?, unknown);
    script.commit(Transition::Release)?;
    assert_eq!(script.refused(admission(&lost, "one")?)?, unknown);
    // Sending it again is a new submission.
    script.start("two")?;
    Ok(())
}

pub(super) fn commits_from_before_a_rolled_back_writer_are_refused<F: Fixture>(
    fixture: F,
) -> Outcome {
    let mut script = Script::new(fixture)?;
    let mark = script.mark();
    script.restart()?;
    // The reset takes the count back, so the next writer repeats it.
    let queued = script.prepare(Transition::Release)?;
    script.reset_to(mark)?;
    let current = script.generation()?;
    let stale = Rejection::StaleWriter { current };
    assert_eq!(script.refused_commit(queued)?, stale);
    Ok(())
}

pub(super) fn a_lost_run_still_names_its_edit<F: Fixture>(fixture: F) -> Outcome {
    let mut script = Script::new(fixture)?;
    let mark = script.mark();
    let lost = script.start("one")?;
    script.respond("one", &["a", "b"])?;
    script.commit(intend("one", "a", "e1", Replay::Never)?)?;
    // A read needs no review, so it is not journaled.
    script.commit(intend("one", "b", "e2", Replay::Allowed)?)?;
    script.reset_to(mark)?;

    assert_eq!(script.load(&Target::Run(id("one")?))?.run, None);
    let effects = script.effects()?;
    let [effect] = effects.as_slice() else {
        return Err(format!("expected only the edit: {effects:?}").into());
    };
    assert_eq!(effect.id, id("e1")?);
    assert_eq!(effect.action.target.as_deref(), Some("e1.rs"));
    assert!(is_uncertain(effect.status));
    let unknown = Rejection::ReceiptUnknown;
    assert_eq!(script.refused(admission(&lost, "one")?)?, unknown);

    script.commit(Transition::Release)?;
    script.start("two")?;
    let head = script.head("two")?;
    let blocked = Rejection::EffectsUnresolved {
        effects: vec![id("e1")?],
    };
    assert_eq!(script.refused(begin("two", head)?)?, blocked);
    script.commit(resolve("e1", Finding::NotDone)?)?;
    // Resolved for good, also for the next reset.
    let mark = script.mark();
    script.reset_to(mark)?;
    assert!(script.open_effects()?.is_empty());
    Ok(())
}

pub(super) fn a_lost_intent_is_still_reviewed<F: Fixture>(fixture: F) -> Outcome {
    let mut script = Script::with_batch(fixture, "one", &["a"])?;
    let mark = script.mark();
    script.commit(intend("one", "a", "e1", Replay::Never)?)?;
    script.reset_to(mark)?;
    script.commit(Transition::Release)?;
    script.commit(confirm("one")?)?;

    // The call looks untouched, but its edit may have been made.
    let Phase::Responded(response) = script.phase("one")? else {
        return Err("the batch must survive".into());
    };
    let state = response.tasks().first().map(|task| &task.state);
    assert_eq!(state, Some(&TaskState::Pending));
    let blocked = Rejection::EffectsUnresolved {
        effects: vec![id("e1")?],
    };
    let again = intend("one", "a", "e2", Replay::Never)?;
    assert_eq!(script.refused(again.clone())?, blocked);

    script.commit(resolve("e1", Finding::Done { result: done() })?)?;
    let ran = Rejection::TaskRan { task: id("a")? };
    assert_eq!(script.refused(again)?, ran);
    let checkpoint = script.writer()?.checkpoint(&id("one")?)?;
    let state = checkpoint.map(|checkpoint| checkpoint.state);
    assert_eq!(state, Some(bytes("response taken")));
    Ok(())
}

pub(super) fn a_reset_goes_past_the_marker<F: Fixture>(fixture: F) -> Outcome {
    let mut script = Script::new(fixture)?;
    let (first, second) = (script.mark(), script.mark());
    script.reset_to(first)?;
    script.commit(Transition::Release)?;
    let lost = script.start("one")?;
    let marked = script.generation()?.reset();
    // The records now know of no reset. Only the marker does.
    script.reset_to(second)?;
    assert!(script.generation()?.reset() > marked);
    script.commit(Transition::Release)?;
    let unknown = Rejection::ReceiptUnknown;
    assert_eq!(script.refused(admission(&lost, "one")?)?, unknown);
    Ok(())
}

pub(super) fn a_lost_database_is_not_a_new_session<F: Fixture>(fixture: F) -> Outcome {
    let mut script = Script::new(fixture)?;
    let lost = script.start("one")?;
    let before = script.generation()?.reset();
    script.kill();
    let scope = script.scope.clone();
    script.fixture.lose_database(&scope);
    let store = script.fixture.store();
    assert!(matches!(store.create(&scope), Err(OpenError::Exists)));
    let view = store.view(&scope, script.now);
    assert!(matches!(view, Err(OpenError::Lost)));

    let held = Rejection::Held {
        reason: HoldReason::DatabaseLost,
    };
    let create = Transition::CreateConversation {
        conversation: id("chat")?,
    };
    // Opening it once more is no review either.
    for _ in 0..2 {
        script.restart()?;
        assert!(script.generation()?.reset() > before);
        assert!(script.writer()?.conversations()?.is_empty());
        assert_eq!(script.refused(create.clone())?, held);
    }
    script.commit(Transition::Release)?;
    script.commit(create)?;
    let unknown = Rejection::ReceiptUnknown;
    assert_eq!(script.refused(admission(&lost, "one")?)?, unknown);
    Ok(())
}

pub(super) fn a_view_shows_a_loss_nobody_recorded<F: Fixture>(fixture: F) -> Outcome {
    let mut script = Script::new(fixture)?;
    let before = script.generation()?;
    let mark = script.mark();
    script.kill();
    let scope = script.scope.clone();
    script.fixture.hard_reset(&scope, mark);
    let view = script.fixture.store().view(&scope, script.now)?;
    let session = view.load(&Target::Session)?.session;
    let held = SessionStatus::Held {
        reason: HoldReason::MayHaveLostCommits,
        since: script.now,
    };
    assert_eq!((session.generation, session.status), (before, held));

    // Looking recorded nothing, so the writer still finds the loss. Once it
    // is reviewed, the same view says so.
    script.restart()?;
    assert_ne!(script.generation()?.reset(), before.reset());
    script.commit(Transition::Release)?;
    let status = view.load(&Target::Session)?.session.status;
    assert_eq!(status, SessionStatus::Open);
    Ok(())
}

/// The log may end before a request that was sent and billed. Nothing is left
/// to show that, so only the person's choice allows a second one.
pub(super) fn a_lost_request_repeats_only_once_confirmed<F: Fixture>(fixture: F) -> Outcome {
    let mut script = Script::new(fixture)?;
    script.start("one")?;
    let mark = script.mark();
    assert_eq!(script.ask("one")?, 1);
    script.reset_to(mark)?;
    let head = script.head("one")?;
    let ask = begin("one", head)?;
    assert_eq!(script.phase("one")?, Phase::Ready);
    assert_eq!(script.refused(ask.clone())?, HELD);
    assert_eq!(script.refused(confirm("one")?)?, HELD);
    script.commit(Transition::Release)?;
    assert_eq!(script.refused(ask.clone())?, unconfirmed("one")?);
    // Neither does another worker make it the person's choice.
    script.restart()?;
    assert_eq!(script.refused(ask)?, unconfirmed("one")?);
    script.commit(confirm("one")?)?;
    script.restart()?;
    assert_eq!(script.ask("one")?, 1);
    Ok(())
}

pub(super) fn a_second_reset_asks_about_the_run_again<F: Fixture>(fixture: F) -> Outcome {
    let mut script = Script::new(fixture)?;
    script.start("one")?;
    reset_and_release(&mut script)?;
    let queued = script.prepare(confirm("one")?)?;
    script.commit(confirm("one")?)?;
    reset_and_release(&mut script)?;
    let head = script.head("one")?;
    assert_eq!(script.refused(begin("one", head)?)?, unconfirmed("one")?);
    // An answer about the first reset does not count for the second.
    let current = script.generation()?;
    let stale = Rejection::StaleWriter { current };
    assert_eq!(script.refused_commit(queued)?, stale);
    script.commit(confirm("one")?)?;
    script.ask("one")?;
    Ok(())
}

pub(super) fn every_step_forward_needs_the_choice<F: Fixture>(fixture: F) -> Outcome {
    let mut script = Script::with_batch(fixture, "one", &["a"])?;
    let refuse = Transition::RefuseTool {
        run: id("one")?,
        task: id("a")?,
        result: done(),
    };
    let signal = WaitOn::Signal(id("ci")?);
    let park = |head| -> Result<Transition, super::Failure> {
        Ok(Transition::Park {
            run: id("one")?,
            head,
            wait: Wait {
                on: signal.clone(),
                expires_at: None,
            },
            state: bytes("parked"),
        })
    };
    let run = intend("one", "a", "e1", Replay::Never)?;
    needs_choice(&mut script, &[run.clone(), refuse, park(Head(0))?])?;
    script.commit(run)?;
    script.commit(record("one", "e1", success(EffectState::Completed))?)?;

    let next = advance("one", Head(0))?;
    let finish = completed("one", Head(0), "answer", None)?;
    needs_choice(&mut script, &[next.clone(), finish])?;
    script.commit(next)?;
    script.commit(park(Head(1))?)?;

    let wake = Transition::Wake {
        run: id("one")?,
        head: Head(1),
        cause: WakeCause::Arrived(signal.clone()),
        state: bytes("woken"),
    };
    needs_choice(&mut script, std::slice::from_ref(&wake))?;
    script.commit(wake)?;
    needs_choice(&mut script, &[begin("one", Head(1))?])?;
    script.ask("one")?;
    Ok(())
}

/// Resets, and expects each step to be refused until the run is confirmed.
fn needs_choice<F: Fixture>(script: &mut Script<F>, steps: &[Transition]) -> Outcome {
    reset_and_release(script)?;
    for step in steps {
        assert_eq!(script.refused(step.clone())?, unconfirmed("one")?);
    }
    script.commit(confirm("one")?)?;
    Ok(())
}

pub(super) fn an_unconfirmed_run_can_be_reviewed_and_ended<F: Fixture>(fixture: F) -> Outcome {
    let mut script = Script::with_batch(fixture, "one", &["a"])?;
    script.commit(intend("one", "a", "e1", Replay::Never)?)?;
    reset_and_release(&mut script)?;
    script.commit(resolve("e1", Finding::Done { result: done() })?)?;
    let entry = Some(addition(Head(0), "one call ran"));
    script.commit(failed("one", entry)?)?;

    script.start("two")?;
    script.ask("two")?;
    reset_and_release(&mut script)?;
    script.commit(Transition::ResolveAttempt {
        run: id("two")?,
        attempt: 1,
        finding: AttemptFinding::AskAgain,
    })?;
    // Settling the request is not the choice to go on.
    let ask = begin("two", Head(1))?;
    assert_eq!(script.refused(ask)?, unconfirmed("two")?);
    script.commit(stop("two")?)?;
    assert_eq!(script.refused(confirm("two")?)?, Rejection::Cancelling);
    script.commit(cancelled("two", None)?)?;

    // One admitted after the review starts at once.
    script.start("three")?;
    script.ask("three")?;
    Ok(())
}

pub(super) fn a_plain_restart_asks_for_no_choice<F: Fixture>(fixture: F) -> Outcome {
    let mut script = Script::new(fixture)?;
    script.start("one")?;
    script.restart()?;
    script.respond("one", &[])?;
    script.exit_and_reopen()?;
    script.commit(advance("one", Head(0))?)?;
    script.restart()?;
    script.ask("one")?;
    Ok(())
}

/// The batch looks untouched, but the journal knows better.
pub(super) fn a_lost_intent_is_not_told_as_never_run<F: Fixture>(fixture: F) -> Outcome {
    let mut script = Script::with_batch(fixture, "one", &["a", "b"])?;
    let mark = script.mark();
    script.commit(intend("one", "a", "e1", Replay::Never)?)?;
    script.reset_to(mark)?;
    script.commit(Transition::Release)?;
    script.commit(confirm("one")?)?;
    let refuse = Transition::RefuseTool {
        run: id("one")?,
        task: id("a")?,
        result: done(),
    };
    let uncertain = Rejection::EffectUncertain { effect: id("e1")? };
    assert_eq!(script.refused(refuse)?, uncertain);

    let view = script.load(&Target::Run(id("one")?))?;
    let phase = view.run.ok_or("the run is missing")?.phase;
    let Phase::Responded(response) = phase else {
        return Err("the batch must survive".into());
    };
    let tasks = response.tasks().iter();
    let told = tasks.map(|t| t.told(&view.effects)).collect::<Vec<_>>();
    assert_eq!(told, [Told::Unknown, Told::NotRun]);
    script.commit(stop("one")?)?;
    let untold = Rejection::HistoryMissing {
        tasks: vec![id("a")?, id("b")?],
    };
    assert_eq!(script.refused(cancelled("one", None)?)?, untold);
    Ok(())
}

fn confirm(run: &str) -> Result<Transition, super::Failure> {
    Ok(Transition::ConfirmRun { run: id(run)? })
}

fn unconfirmed(run: &str) -> Result<Rejection, super::Failure> {
    Ok(Rejection::RunUnconfirmed { run: id(run)? })
}

fn reset_and_release<F: Fixture>(script: &mut Script<F>) -> Outcome {
    let mark = script.mark();
    script.reset_to(mark)?;
    script.commit(Transition::Release)?;
    Ok(())
}
