use {
    super::{
        Fixture, Outcome,
        script::{
            Script, USAGE, accepted, addition, advance, begin, bytes, done, failed, failure, id,
            intend, intent, record, responded, success,
        },
    },
    crate::durable::{
        Action, AttemptFinding, AttemptOutcome, CommitError, EffectState, EffectStatus, Evidence,
        Finding, KeptKind, MAX_ACTION_BYTES, MAX_JOURNAL_BYTES, MAX_JOURNAL_ENTRIES, Phase,
        Rejection, Replay, StoreReader, StoreWriter, Target, TaskState, Transition,
    },
};

fn resolve(run: &str, effect: &str, finding: Finding) -> Result<Transition, super::Failure> {
    Ok(Transition::ResolveEffect {
        run: id(run)?,
        effect: id(effect)?,
        finding,
        by: Evidence::Person,
    })
}

fn states<F: Fixture>(script: &mut Script<F>, run: &str) -> Result<Vec<TaskState>, super::Failure> {
    let phase = script.phase(run)?;
    let Phase::Responded(response) = phase else {
        return Err(format!("no batch in {phase:?}").into());
    };
    Ok(response.tasks().iter().map(|t| t.state.clone()).collect())
}

pub(super) fn a_failure_does_not_settle_an_uncertain_effect<F: Fixture>(fixture: F) -> Outcome {
    let mut script = Script::with_batch(fixture, "one", &["a"])?;
    script.commit(intend("one", "a", "e1", Replay::Never)?)?;
    script.commit(record("one", "e1", failure(EffectState::Uncertain))?)?;
    script.restart()?;

    let reported = TaskState::Open { effect: id("e1")? };
    assert_eq!(states(&mut script, "one")?, [reported]);
    let timed_out = (String::from("a"), KeptKind::Failure, bytes("timed out"));
    assert_eq!(script.kept("one")?, [timed_out]);
    let uncertain = Rejection::EffectUncertain { effect: id("e1")? };
    let claim = record("one", "e1", failure(EffectState::Completed))?;
    assert_eq!(script.refused(claim)?, uncertain);
    let again = intend("one", "a", "e2", Replay::Never)?;
    assert_eq!(script.refused(again)?, uncertain);
    let head = script.head("one")?;
    let unsettled = Rejection::TasksUnsettled;
    assert_eq!(script.refused(advance("one", head)?)?, unsettled);

    // Failing the run does not clear it either, and the next one waits.
    let entry = Some(addition(head, "one call is unknown"));
    script.commit(failed("one", entry)?)?;
    script.start("two")?;
    let blocked = Rejection::EffectsUnresolved {
        effects: vec![id("e1")?],
    };
    let head = script.head("two")?;
    assert_eq!(script.refused(begin("two", head)?)?, blocked);
    script.commit(resolve("one", "e1", Finding::NotDone)?)?;
    script.ask("two")?;
    Ok(())
}

pub(super) fn a_confirmed_failure_settles<F: Fixture>(fixture: F) -> Outcome {
    let mut script = Script::with_batch(fixture, "one", &["a", "b"])?;
    script.commit(intend("one", "a", "e1", Replay::Never)?)?;
    // Siblings run side by side.
    script.commit(intend("one", "b", "e2", Replay::Never)?)?;
    script.commit(record("one", "e1", failure(EffectState::Completed))?)?;
    script.commit(record("one", "e2", failure(EffectState::NotDispatched))?)?;
    assert!(script.open_effects()?.is_empty());
    let settled = [TaskState::Ran, TaskState::NotRun];
    assert_eq!(states(&mut script, "one")?, settled);
    let timed_out = |task: &str| (task.to_owned(), KeptKind::Failure, bytes("timed out"));
    assert_eq!(script.kept("one")?, [timed_out("a"), timed_out("b")]);

    let ran = Rejection::TaskRan { task: id("a")? };
    let again = intend("one", "a", "e3", Replay::Never)?;
    assert_eq!(script.refused(again)?, ran);
    // What certainly did not run may be tried again.
    script.commit(intend("one", "b", "e4", Replay::Never)?)?;
    script.commit(record("one", "e4", success(EffectState::Completed))?)?;
    let ok = (String::from("b"), KeptKind::Success, bytes("ok"));
    assert_eq!(script.kept("one")?, [timed_out("a"), ok]);
    let head = script.head("one")?;
    script.commit(advance("one", head)?)?;
    Ok(())
}

pub(super) fn resolving_one_of_two_effects_still_blocks<F: Fixture>(fixture: F) -> Outcome {
    let mut script = Script::with_batch(fixture, "one", &["a", "b", "c"])?;
    script.commit(intend("one", "a", "e1", Replay::Never)?)?;
    script.commit(intend("one", "b", "e2", Replay::Never)?)?;
    let running = Rejection::EffectInFlight { effect: id("e1")? };
    let early = resolve("one", "e1", Finding::NotDone)?;
    assert_eq!(script.refused(early)?, running);
    script.restart()?;

    let third = intend("one", "c", "e3", Replay::Never)?;
    let blocked = Rejection::EffectsUnresolved {
        effects: vec![id("e1")?, id("e2")?],
    };
    let Rejection::EffectsUnresolved { mut effects } = script.refused(third.clone())? else {
        return Err("both effects must block".into());
    };
    effects.sort();
    assert_eq!(Rejection::EffectsUnresolved { effects }, blocked);

    script.commit(resolve("one", "e1", Finding::Done { result: done() })?)?;
    let blocked = Rejection::EffectsUnresolved {
        effects: vec![id("e2")?],
    };
    assert_eq!(script.refused(third.clone())?, blocked);
    let gone = Rejection::UnknownEffect { effect: id("e1")? };
    let twice = resolve("one", "e1", Finding::NotDone)?;
    assert_eq!(script.refused(twice)?, gone);

    script.commit(resolve("one", "e2", Finding::NotDone)?)?;
    script.commit(third)?;
    let states = states(&mut script, "one")?;
    assert_eq!(states.first(), Some(&TaskState::Ran));
    assert_eq!(states.get(1), Some(&TaskState::Pending));
    Ok(())
}

pub(super) fn an_action_not_done_keeps_its_intent<F: Fixture>(fixture: F) -> Outcome {
    let mut script = Script::with_batch(fixture, "one", &["a"])?;
    script.commit(intend("one", "a", "e1", Replay::Never)?)?;
    script.restart()?;
    let intent = script.writer()?.evidence(&id("e1")?)?;
    let intent = intent.ok_or("no intent")?;
    assert!(script.kept("one")?.is_empty());

    script.commit(resolve("one", "e1", Finding::NotDone)?)?;
    script.restart()?;
    assert_eq!(script.writer()?.evidence(&id("e1")?)?, None);
    let kept = (String::from("a"), KeptKind::Intent, intent);
    assert_eq!(script.kept("one")?, [kept]);
    // The outcome of the next dispatch takes its place.
    script.commit(intend("one", "a", "e2", Replay::Never)?)?;
    script.commit(record("one", "e2", success(EffectState::Completed))?)?;
    let ok = (String::from("a"), KeptKind::Success, bytes("ok"));
    assert_eq!(script.kept("one")?, [ok]);
    Ok(())
}

pub(super) fn an_interrupted_edit_waits_for_review<F: Fixture>(fixture: F) -> Outcome {
    let mut script = Script::with_batch(fixture, "one", &["a", "b", "c"])?;
    for (task, effect) in [("a", "e1"), ("b", "e2")] {
        script.commit(intend("one", task, effect, Replay::Allowed)?)?;
        script.commit(record("one", effect, success(EffectState::Completed))?)?;
    }
    script.commit(intend("one", "c", "e3", Replay::Never)?)?;
    script.restart()?;

    // The two that finished are kept and the third is not repeated.
    let states = states(&mut script, "one")?;
    assert_eq!(states.get(..2), Some(&[TaskState::Ran, TaskState::Ran][..]));
    let ok = |task: &str| (task.to_owned(), KeptKind::Success, bytes("ok"));
    assert_eq!(script.kept("one")?, [ok("a"), ok("b")]);
    let uncertain = Rejection::EffectUncertain { effect: id("e3")? };
    for replay in [Replay::Never, Replay::Allowed] {
        let again = intend("one", "c", "e4", replay)?;
        assert_eq!(script.refused(again)?, uncertain);
    }
    let late = record("one", "e3", success(EffectState::Completed))?;
    assert_eq!(script.refused(late)?, uncertain);
    script.commit(resolve("one", "e3", Finding::Done { result: done() })?)?;
    let head = script.head("one")?;
    script.commit(advance("one", head)?)?;
    Ok(())
}

pub(super) fn an_interrupted_read_runs_again_if_both_policies_allow<F: Fixture>(
    fixture: F,
) -> Outcome {
    let mut script = Script::with_batch(fixture, "one", &["a", "b"])?;
    script.commit(intend("one", "a", "e1", Replay::Allowed)?)?;
    let running = Rejection::EffectInFlight { effect: id("e1")? };
    let again = intend("one", "a", "e2", Replay::Allowed)?;
    assert_eq!(script.refused(again.clone())?, running);
    script.restart()?;

    let uncertain = Rejection::EffectUncertain { effect: id("e1")? };
    let stricter = intend("one", "a", "e2", Replay::Never)?;
    assert_eq!(script.refused(stricter)?, uncertain);
    // It holds nothing else up.
    script.commit(intend("one", "b", "e3", Replay::Never)?)?;
    script.commit(record("one", "e3", success(EffectState::Completed))?)?;
    script.commit(again)?;
    assert_eq!(script.open_effects()?, [id("e2")?]);
    script.commit(record("one", "e2", success(EffectState::Completed))?)?;
    let head = script.head("one")?;
    script.commit(advance("one", head)?)?;
    Ok(())
}

pub(super) fn a_dropped_read_runs_again<F: Fixture>(fixture: F) -> Outcome {
    let drop_read = |effect: &str| -> Result<Transition, super::Failure> {
        let (run, effect) = (id("one")?, id(effect)?);
        Ok(Transition::DropRead { run, effect })
    };
    let mut script = Script::with_batch(fixture, "one", &["a", "b"])?;
    script.commit(intend("one", "a", "e1", Replay::Allowed)?)?;
    script.commit(intend("one", "b", "e2", Replay::Never)?)?;
    script.commit(drop_read("e1")?)?;
    assert_eq!(script.open_effects()?, [id("e2")?]);
    let pending = states(&mut script, "one")?;
    assert_eq!(pending.first(), Some(&TaskState::Pending));
    let kept = (
        String::from("a"),
        KeptKind::Intent,
        bytes("before and after"),
    );
    assert_eq!(script.kept("one")?, [kept]);

    // Only once, and never an edit.
    let unknown = Rejection::UnknownEffect { effect: id("e1")? };
    assert_eq!(script.refused(drop_read("e1")?)?, unknown);
    let uncertain = Rejection::EffectUncertain { effect: id("e2")? };
    assert_eq!(script.refused(drop_read("e2")?)?, uncertain);
    script.commit(record("one", "e2", success(EffectState::Completed))?)?;

    script.commit(intend("one", "a", "e3", Replay::Allowed)?)?;
    script.commit(record("one", "e3", success(EffectState::Completed))?)?;
    let head = script.head("one")?;
    script.commit(advance("one", head)?)?;
    Ok(())
}

pub(super) fn a_read_given_up_on_holds_nothing_up<F: Fixture>(fixture: F) -> Outcome {
    let mut script = Script::with_batch(fixture, "one", &["a", "b"])?;
    script.commit(intend("one", "a", "e1", Replay::Allowed)?)?;
    script.commit(record("one", "e1", failure(EffectState::Uncertain))?)?;
    let states = states(&mut script, "one")?;
    assert_eq!(states.first(), Some(&TaskState::Ran));
    assert!(script.open_effects()?.is_empty());

    script.commit(intend("one", "b", "e2", Replay::Never)?)?;
    script.commit(record("one", "e2", success(EffectState::Completed))?)?;
    let head = script.head("one")?;
    script.commit(advance("one", head)?)?;
    Ok(())
}

pub(super) fn a_lost_model_response_waits_for_review<F: Fixture>(fixture: F) -> Outcome {
    let mut script = Script::new(fixture)?;
    script.start("one")?;
    let head = script.head("one")?;
    assert_eq!(script.ask("one")?, 1);
    let running = Rejection::AttemptInFlight { attempt: 1 };
    assert_eq!(script.refused(begin("one", head)?)?, running);
    script.restart()?;

    let uncertain = Rejection::AttemptUncertain { attempt: 1 };
    assert_eq!(script.refused(begin("one", head)?)?, uncertain);
    assert_eq!(script.refused(responded("one", 1, &[])?)?, uncertain);
    script.commit(Transition::ResolveAttempt {
        run: id("one")?,
        attempt: 1,
        finding: AttemptFinding::AskAgain,
    })?;

    // One that certainly was not accepted needs no review.
    assert_eq!(script.ask("one")?, 2);
    script.commit(Transition::RecordAttempt {
        run: id("one")?,
        attempt: 2,
        outcome: AttemptOutcome::NotAccepted {
            state: Some(bytes("one retry")),
        },
    })?;
    let checkpoint = script.writer()?.checkpoint(&id("one")?)?;
    assert_eq!(checkpoint.map(|c| c.state), Some(bytes("one retry")));
    assert_eq!(script.ask("one")?, 3);
    script.commit(Transition::RecordAttempt {
        run: id("one")?,
        attempt: 3,
        outcome: AttemptOutcome::Uncertain,
    })?;
    let uncertain = Rejection::AttemptUncertain { attempt: 3 };
    assert_eq!(script.refused(begin("one", head)?)?, uncertain);
    script.commit(Transition::ResolveAttempt {
        run: id("one")?,
        attempt: 3,
        finding: AttemptFinding::Retrieved(accepted(&[])?),
    })?;
    assert_eq!(script.run("one")?.usage, USAGE);
    script.finish("one", "answer")?;
    Ok(())
}

pub(super) fn a_full_journal_refuses_and_writes_nothing<F: Fixture>(fixture: F) -> Outcome {
    let names = (0..=MAX_JOURNAL_ENTRIES).map(|n| format!("t{n}"));
    let names = names.collect::<Vec<_>>();
    let tasks = names.iter().map(String::as_str).collect::<Vec<_>>();
    let mut script = Script::with_batch(fixture, "one", &tasks)?;
    let (last, rest) = tasks.split_last().ok_or("no tasks")?;
    for task in rest {
        script.commit(intend("one", task, &format!("e-{task}"), Replay::Never)?)?;
    }
    let before = script.run("one")?;
    let open = script.open_effects()?;
    let over = intend("one", last, "e-last", Replay::Never)?;
    let commit = script.prepare(over.clone())?;
    let refused = script.writer()?.commit(commit);
    assert!(matches!(refused, Err(CommitError::JournalFull)));
    assert_eq!(script.run("one")?, before);
    assert_eq!(script.open_effects()?, open);

    // A read takes no room, and a settled action gives its room back.
    script.commit(intend("one", last, "e-read", Replay::Allowed)?)?;
    script.commit(record(
        "one",
        "e-read",
        failure(EffectState::NotDispatched),
    )?)?;
    script.commit(record("one", "e-t0", success(EffectState::Completed))?)?;
    script.commit(over)?;
    Ok(())
}

/// As many as the runner runs at once by default, each told at any length.
pub(super) fn long_actions_fit_the_journal<F: Fixture>(fixture: F) -> Outcome {
    let tasks = ["a", "b", "c", "d", "e", "f", "g", "h"];
    let mut script = Script::with_batch(fixture, "one", &tasks)?;
    let long = "é".repeat(MAX_JOURNAL_BYTES);
    for task in tasks {
        let mut intent = intent(&format!("e-{task}"), Replay::Never)?;
        intent.action = Action::new(long.clone(), Some(format!("/{long}")));
        script.commit(Transition::IntendTool {
            run: id("one")?,
            task: id(task)?,
            intent,
        })?;
    }
    script.restart()?;
    let open = script.writer()?.load(&Target::Session)?.effects;
    assert_eq!(open.len(), tasks.len());
    for effect in open {
        let (tool, target) = (effect.action.tool(), effect.action.target());
        let target = target.ok_or("no target")?;
        assert!(tool.len() + target.len() <= MAX_ACTION_BYTES);
        assert!(tool.starts_with('é') && tool.ends_with('…'), "{tool}");
        assert!(target.starts_with("/é") && target.ends_with('…'));
    }
    Ok(())
}

/// Used by the reset cases too: an effect nobody has reported on.
pub(super) fn is_uncertain(status: EffectStatus) -> bool {
    matches!(status, EffectStatus::Uncertain { .. })
}
