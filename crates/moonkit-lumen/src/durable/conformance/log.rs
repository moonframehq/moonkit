//! A conversation's log, and that it never parts from the step it was saved
//! with.

use {
    super::{
        Fixture, Outcome,
        script::{
            Script, accepted, addition, additions, advance, body, bytes, cancelled, failed,
            failure, id, intend, record, stop, success,
        },
    },
    crate::durable::{
        Admission, AttemptFinding, AttemptOutcome, Checkpoint, CheckpointHeader, ConversationId,
        ConversationState, EffectState, Ending, Head, KeptKind, Payload, Rejection, Replay,
        Responded, StoreReader, Submission, Target, Transition, UnixMillis,
    },
};

fn respond(
    run: &str,
    attempt: u32,
    head: Head,
    entries: &[&str],
) -> Result<Transition, super::Failure> {
    Ok(Transition::RecordAttempt {
        run: id(run)?,
        attempt,
        outcome: AttemptOutcome::Responded(Responded {
            added: Some(additions(head, entries)),
            ..accepted(&["a"])?
        }),
    })
}

fn step(head: Head, state: &str) -> Result<Option<Checkpoint>, super::Failure> {
    Ok(Some(Checkpoint {
        header: CheckpointHeader {
            run: id("one")?,
            head,
        },
        state: bytes(state),
    }))
}

/// Where the conversation is, and what its last addition said.
fn place<F: Fixture>(script: &mut Script<F>) -> Result<(Head, Option<Payload>), super::Failure> {
    let chat = script.load(&Target::Conversation(id("chat")?))?;
    match chat.conversation.ok_or("no conversation")?.state {
        ConversationState::Live { head, log, .. } => Ok((head, log)),
        ConversationState::Deleted => Err("the conversation is gone".into()),
    }
}

pub(super) fn a_step_and_its_records_are_saved_together<F: Fixture>(fixture: F) -> Outcome {
    let mut script = Script::new(fixture)?;
    script.start("one")?;
    let one = id("one")?;
    let attempt = script.ask("one")?;
    // Refused with all it has. `refused` compares everything saved.
    let moved = Rejection::HeadChanged {
        expected: Head(5),
        actual: Head(0),
    };
    let elsewhere = respond("one", attempt, Head(5), &["prompt"])?;
    assert_eq!(script.refused(elsewhere)?, moved);
    assert_eq!(
        script.writer()?.checkpoint(&one)?,
        step(Head(0), "first state")?
    );

    script.commit(respond("one", attempt, Head(0), &["run", "prompt"])?)?;
    script.restart()?;
    assert_eq!(script.logged()?, ["run", "prompt"]);
    assert_eq!(place(&mut script)?, (Head(2), Some(bytes("log of 2"))));
    assert_eq!(script.head("one")?, Head(2));
    assert_eq!(
        script.writer()?.checkpoint(&one)?,
        step(Head(2), "response taken")?
    );

    script.commit(intend("one", "a", "e1", Replay::Never)?)?;
    script.commit(record("one", "e1", success(EffectState::Completed))?)?;
    script.commit(advance("one", Head(2))?)?;
    script.restart()?;
    assert_eq!(script.logged()?, ["run", "prompt", "batch"]);
    assert_eq!(
        script.writer()?.checkpoint(&one)?,
        step(Head(3), "next state")?
    );
    // A step without records moves nothing and keeps the state.
    script.respond("one", &[])?;
    script.commit(Transition::Advance {
        run: one.clone(),
        head: Head(3),
        state: None,
        added: None,
    })?;
    assert_eq!(place(&mut script)?, (Head(3), Some(bytes("log of 3"))));
    assert_eq!(
        script.writer()?.checkpoint(&one)?,
        step(Head(3), "next state")?
    );
    Ok(())
}

/// Nothing of a response that came after Stop is kept but its usage.
pub(super) fn a_response_after_stop_adds_nothing<F: Fixture>(fixture: F) -> Outcome {
    let mut script = Script::new(fixture)?;
    script.start("one")?;
    let attempt = script.ask("one")?;
    script.commit(stop("one")?)?;
    script.commit(respond("one", attempt, Head(0), &["prompt"])?)?;
    assert!(script.log()?.is_empty());
    assert_eq!(place(&mut script)?, (Head(0), None));
    script.commit(cancelled("one", None)?)?;
    assert!(script.log()?.is_empty());
    Ok(())
}

pub(super) fn the_log_has_no_gaps<F: Fixture>(fixture: F) -> Outcome {
    let mut script = Script::new(fixture)?;
    let mut expected = Vec::new();
    for (run, count) in [("one", 1), ("two", 3), ("three", 7)] {
        script.start(run)?;
        let (head, _) = place(&mut script)?;
        let texts = (0..count).map(|n| format!("{run} {n}")).collect::<Vec<_>>();
        let entries = texts.iter().map(String::as_str).collect::<Vec<_>>();
        let attempt = script.ask(run)?;
        script.commit(respond(run, attempt, head, &entries)?)?;
        script.restart()?;
        let end = head.after(count);
        script.commit(failed(run, Some(addition(end, run)))?)?;
        script.restart()?;
        expected.extend(texts);
        expected.push(run.to_owned());
    }
    // Checks the place of each as well.
    assert_eq!(script.logged()?, expected);
    let chat = id("chat")?;
    for limit in 1..=expected.len() + 1 {
        let mut pages = Vec::new();
        let mut after = Head::default();
        loop {
            let page = script.writer()?.entries(&chat, after, limit)?;
            let Some(last) = page.last() else {
                break;
            };
            assert!(page.len() <= limit);
            after = last.header.head;
            pages.extend(page);
        }
        assert_eq!(pages, script.log()?, "pages of {limit}");
    }
    Ok(())
}

/// Entries, the step, what is kept of calls and the conversation go back to
/// the same moment.
pub(super) fn a_reset_takes_records_and_step_alike<F: Fixture>(fixture: F) -> Outcome {
    let mut script = Script::new(fixture)?;
    script.start("one")?;
    let attempt = script.ask("one")?;
    script.commit(respond("one", attempt, Head(0), &["run", "prompt"])?)?;
    script.commit(intend("one", "a", "e1", Replay::Allowed)?)?;
    script.commit(record("one", "e1", success(EffectState::Completed))?)?;
    let kept = script.kept("one")?;
    assert_eq!(kept.len(), 1);
    let mark = script.mark();
    script.commit(advance("one", Head(2))?)?;
    assert!(script.kept("one")?.is_empty());
    script.reset_to(mark)?;

    assert_eq!(script.logged()?, ["run", "prompt"]);
    assert_eq!(place(&mut script)?, (Head(2), Some(bytes("log of 2"))));
    assert_eq!(script.head("one")?, Head(2));
    let saved = script.writer()?.checkpoint(&id("one")?)?;
    assert_eq!(saved, step(Head(2), "response taken")?);
    assert_eq!(script.kept("one")?, kept);

    // The lost places are free again.
    script.commit(Transition::Release)?;
    script.commit(Transition::ConfirmRun { run: id("one")? })?;
    script.commit(failed("one", Some(additions(Head(2), &["x", "y"])))?)?;
    assert_eq!(script.logged()?, ["run", "prompt", "x", "y"]);
    Ok(())
}

pub(super) fn a_deleted_conversation_takes_its_log<F: Fixture>(fixture: F) -> Outcome {
    let mut script = Script::new(fixture)?;
    let other: ConversationId = id("other")?;
    script.commit(Transition::CreateConversation {
        conversation: other.clone(),
    })?;
    let reset = script.generation()?.reset();
    let prompt = Submission::freeze(id("elsewhere")?, other.clone(), reset, body("hi"));
    let admitted = script.admit(&prompt, "elsewhere")?;
    assert!(matches!(admitted, Admission::Admitted { .. }));
    let attempt = script.ask("elsewhere")?;
    script.commit(respond("elsewhere", attempt, Head(0), &["theirs"])?)?;
    script.commit(intend("elsewhere", "a", "e1", Replay::Allowed)?)?;
    script.commit(record("elsewhere", "e1", success(EffectState::Completed))?)?;

    script.answer("one", None)?;
    assert_eq!(script.logged()?, ["answer"]);
    script.commit(Transition::DeleteConversation {
        conversation: id("chat")?,
    })?;
    script.restart()?;
    assert!(script.log()?.is_empty());
    assert_eq!(script.writer()?.checkpoint(&id("one")?)?, None);
    // The other one keeps all of its own.
    assert_eq!(script.writer()?.entries(&other, Head(0), 9)?.len(), 1);
    assert_eq!(script.kept("elsewhere")?.len(), 1);
    assert!(script.writer()?.checkpoint(&id("elsewhere")?)?.is_some());
    Ok(())
}

/// Until then the run must be able to give them to the model, and after it
/// only the log does.
pub(super) fn results_go_in_the_commit_that_ends_their_batch<F: Fixture>(fixture: F) -> Outcome {
    let mut script = Script::with_batch(fixture, "one", &["a", "b", "c"])?;
    script.commit(intend("one", "a", "e1", Replay::Never)?)?;
    script.commit(record("one", "e1", success(EffectState::Completed))?)?;
    script.commit(Transition::RefuseTool {
        run: id("one")?,
        task: id("b")?,
        result: failure(EffectState::NotDispatched).result,
    })?;
    let early = advance("one", Head(0))?;
    assert_eq!(script.refused(early)?, Rejection::TasksUnsettled);
    script.commit(intend("one", "c", "e3", Replay::Never)?)?;
    script.commit(record("one", "e3", failure(EffectState::Completed))?)?;
    script.restart()?;
    let kept = |task: &str, kind, text| (task.to_owned(), kind, bytes(text));
    let all = [
        kept("a", KeptKind::Success, "ok"),
        kept("b", KeptKind::Failure, "timed out"),
        kept("c", KeptKind::Failure, "timed out"),
    ];
    assert_eq!(script.kept("one")?, all);
    script.commit(advance("one", Head(0))?)?;
    assert!(script.kept("one")?.is_empty());
    assert_eq!(script.logged()?, ["batch"]);

    // The end of a run is the end of its last batch.
    let attempt = script.ask("one")?;
    script.commit(respond("one", attempt, Head(1), &[])?)?;
    script.commit(intend("one", "a", "e4", Replay::Never)?)?;
    script.commit(record("one", "e4", success(EffectState::Completed))?)?;
    script.commit(stop("one")?)?;
    assert_eq!(script.kept("one")?, [kept("a", KeptKind::Success, "ok")]);
    script.commit(cancelled("one", Some(addition(Head(1), "last")))?)?;
    script.restart()?;
    assert!(script.kept("one")?.is_empty());
    assert_eq!(script.logged()?, ["batch", "last"]);
    Ok(())
}

/// Going on, or ending in any way, deletes the results. So the log has to get
/// the batch in the same commit, and an addition without entries gives none.
pub(super) fn a_batch_never_ends_untold<F: Fixture>(fixture: F) -> Outcome {
    let mut script = Script::with_batch(fixture, "one", &["a", "b"])?;
    for (task, effect) in [("a", "e1"), ("b", "e2")] {
        script.commit(intend("one", task, effect, Replay::Never)?)?;
        script.commit(record("one", effect, success(EffectState::Completed))?)?;
    }
    let untold = Rejection::HistoryMissing {
        tasks: vec![id("a")?, id("b")?],
    };
    let run = id("one")?;
    let nothing = [None, Some(additions(Head(0), &[]))];
    for added in nothing.clone() {
        let advance = Transition::Advance {
            run: id("one")?,
            head: Head(0),
            state: Some(bytes("next state")),
            added: added.clone(),
        };
        let completed = Transition::Finish {
            run: id("one")?,
            ending: Ending::Completed {
                answer: bytes("answer"),
                until: None,
                added: added.clone(),
            },
        };
        for transition in [advance, completed, failed("one", added)?] {
            // `refused` also checks that the results are still there.
            assert_eq!(script.refused(transition)?, untold);
        }
    }
    assert_eq!(script.writer()?.kept(&run)?.len(), 2);
    script.commit(stop("one")?)?;
    for added in nothing {
        assert_eq!(script.refused(cancelled("one", added)?)?, untold);
    }
    script.commit(cancelled("one", Some(addition(Head(0), "batch")))?)?;
    assert_eq!(script.logged()?, ["batch"]);
    Ok(())
}

pub(super) fn a_lost_answer_still_costs_its_time<F: Fixture>(fixture: F) -> Outcome {
    let mut script = Script::new(fixture)?;
    script.start("one")?;
    let ask_again = |attempt| -> Result<Transition, super::Failure> {
        Ok(Transition::ResolveAttempt {
            run: id("one")?,
            attempt,
            finding: AttemptFinding::AskAgain,
        })
    };
    for (attempt, lost) in [(1, 300), (2, 600)] {
        assert_eq!(script.ask("one")?, attempt);
        script.now = UnixMillis(script.now.0 + 300);
        script.commit(Transition::RecordAttempt {
            run: id("one")?,
            attempt,
            outcome: AttemptOutcome::Uncertain,
        })?;
        // The time a person takes is not the run's.
        script.now = UnixMillis(script.now.0 + 5_000);
        script.commit(ask_again(attempt)?)?;
        script.restart()?;
        assert_eq!(script.run("one")?.lost_ms, lost);
    }
    // Nobody knows how long a worker that died still waited.
    script.ask("one")?;
    script.now = UnixMillis(script.now.0 + 5_000);
    script.restart()?;
    script.commit(ask_again(3)?)?;
    assert_eq!(script.run("one")?.lost_ms, 600);
    // Every state saved from here on counts it.
    script.respond("one", &["a"])?;
    assert_eq!(script.run("one")?.lost_ms, 0);
    Ok(())
}
