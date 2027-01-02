use {
    super::{
        Fixture, Outcome,
        script::{Script, admission, bytes, id, submission_target},
    },
    crate::durable::{
        Admission, Answer, Outcome as Ended, ReceiptState, Rejection, StoreReader, Transition,
        UnixMillis,
    },
};

pub(super) fn a_changed_payload_under_a_used_id_is_refused<F: Fixture>(fixture: F) -> Outcome {
    let mut script = Script::new(fixture)?;
    script.start("one")?;
    let changed = script.submission("p-one", "something else")?;
    let expected = Rejection::FingerprintMismatch { run: id("one")? };
    assert_eq!(script.refused(admission(&changed, "two")?)?, expected);

    // Still, once it is over and another process answers.
    script.respond("one", &[])?;
    script.finish("one", "answer")?;
    script.restart()?;
    assert_eq!(script.refused(admission(&changed, "two")?)?, expected);
    Ok(())
}

pub(super) fn a_retry_gets_its_run_while_another_holds_the_slot<F: Fixture>(fixture: F) -> Outcome {
    let mut script = Script::new(fixture)?;
    let first = script.start("one")?;
    let running = Admission::Running { run: id("one")? };
    assert_eq!(script.admit(&first, "again")?, running);
    script.respond("one", &[])?;
    script.finish("one", "answer")?;

    let second = script.start("two")?;
    script.restart()?;
    let before = script
        .load(&crate::durable::Target::Session)?
        .session
        .commits;
    let settled = Admission::Settled {
        run: id("one")?,
        outcome: Ended::Completed(Answer::Kept {
            answer: bytes("answer"),
            until: None,
        }),
    };
    assert_eq!(script.admit(&first, "again")?, settled);
    assert_eq!(script.admit(&second, "again")?, Admission::Running {
        run: id("two")?
    });
    let after = script
        .load(&crate::durable::Target::Session)?
        .session
        .commits;
    assert_eq!(before, after, "a repeated submission writes nothing");

    let frozen = script.writer()?.submission(&id("chat")?, &id("p-one")?)?;
    assert_eq!(frozen, Some(first));

    let third = script.submission("p-three", "three")?;
    let busy = Rejection::ConversationBusy { active: id("two")? };
    assert_eq!(script.refused(admission(&third, "three")?)?, busy);
    Ok(())
}

pub(super) fn an_expired_answer_never_runs_again<F: Fixture>(fixture: F) -> Outcome {
    let mut script = Script::new(fixture)?;
    let until = UnixMillis(5_000);
    let submission = script.answer("one", Some(until))?;
    script.now = UnixMillis(4_999);
    let Admission::Settled { .. } = script.admit(&submission, "again")? else {
        return Err("the answer expired early".into());
    };
    script.now = until;
    script.restart()?;
    let expired = Admission::AnswerExpired { run: id("one")? };
    assert_eq!(script.admit(&submission, "again")?, expired);
    Ok(())
}

pub(super) fn a_deleted_answer_leaves_its_receipt<F: Fixture>(fixture: F) -> Outcome {
    let mut script = Script::new(fixture)?;
    let submission = script.answer("one", None)?;
    script.commit(Transition::DeleteAnswer {
        conversation: id("chat")?,
        submission: id("p-one")?,
    })?;
    script.restart()?;
    let receipt = script.load(&submission_target("p-one")?)?.receipt;
    let receipt = receipt.ok_or("the receipt is gone")?;
    assert_eq!(receipt.fingerprint, submission.fingerprint());
    let expired = ReceiptState::Settled(Ended::Completed(Answer::Expired));
    assert_eq!(receipt.state, expired);
    let expired = Admission::AnswerExpired { run: id("one")? };
    assert_eq!(script.admit(&submission, "again")?, expired);
    Ok(())
}

pub(super) fn a_deleted_conversation_is_never_recreated<F: Fixture>(fixture: F) -> Outcome {
    let mut script = Script::new(fixture)?;
    let submission = script.start("one")?;
    let delete = Transition::DeleteConversation {
        conversation: id("chat")?,
    };
    let busy = Rejection::ConversationBusy { active: id("one")? };
    assert_eq!(script.refused(delete.clone())?, busy);
    script.respond("one", &[])?;
    script.finish("one", "answer")?;
    script.commit(delete)?;
    script.restart()?;

    let gone = Rejection::ConversationDeleted;
    assert_eq!(script.refused(admission(&submission, "one")?)?, gone);
    let create = Transition::CreateConversation {
        conversation: id("chat")?,
    };
    assert_eq!(script.refused(create)?, gone);
    let view = script.load(&submission_target("p-one")?)?;
    assert_eq!(view.receipt, None);
    let writer = script.writer()?;
    assert_eq!(writer.checkpoint(&id("one")?)?, None);
    assert_eq!(writer.submission(&id("chat")?, &id("p-one")?)?, None);
    let entries = writer.entries(&id("chat")?, Default::default(), 10)?;
    assert!(entries.is_empty());
    Ok(())
}
