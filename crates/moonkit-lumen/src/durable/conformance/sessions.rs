use {
    super::{
        Fixture, Outcome,
        script::{Script, advance, begin, id, scope},
    },
    crate::durable::{
        Head, HoldReason, OpenError, Rejection, SessionStatus, Store, StoreReader, StoreWriter,
        Target, Transition, Wait, WaitOn, WakeCause,
    },
};

pub(super) fn a_session_is_created_once_and_never_by_opening<F: Fixture>(fixture: F) -> Outcome {
    let scope = scope("new")?;
    let at = Default::default();
    let store = fixture.store();
    assert!(matches!(store.open(&scope, at), Err(OpenError::Unknown)));
    assert!(matches!(store.view(&scope, at), Err(OpenError::Unknown)));
    let writer = store.create(&scope)?;
    assert!(matches!(store.create(&scope), Err(OpenError::Exists)));
    drop(writer);
    assert!(matches!(store.create(&scope), Err(OpenError::Exists)));
    store.open(&scope, at)?;
    Ok(())
}

pub(super) fn a_session_has_one_writer<F: Fixture>(fixture: F) -> Outcome {
    let mut script = Script::new(fixture)?;
    let first = script.generation()?;
    let scope = script.scope.clone();
    let second = script.fixture.store().open(&scope, script.now);
    assert!(matches!(second, Err(OpenError::Busy)));
    script.restart()?;
    let second = script.generation()?;
    assert_ne!(first, second);
    script.exit_and_reopen()?;
    assert_ne!(second, script.generation()?);
    let status = script.load(&Target::Session)?.session.status;
    assert_eq!(status, SessionStatus::Open);
    Ok(())
}

pub(super) fn a_queued_commit_and_answer_die_with_their_writer<F: Fixture>(fixture: F) -> Outcome {
    let mut script = Script::with_batch(fixture, "one", &["a"])?;
    let approval = WaitOn::Approval(id("a")?);
    script.commit(Transition::Park {
        run: id("one")?,
        head: Head(0),
        wait: Wait {
            on: approval.clone(),
            expires_at: None,
        },
        state: super::script::bytes("parked"),
    })?;
    let stop = script.prepare(super::script::stop("one")?)?;
    let answer = script.prepare(Transition::Wake {
        run: id("one")?,
        head: Head(0),
        cause: WakeCause::Arrived(approval),
        state: super::script::bytes("approved"),
    })?;
    script.restart()?;
    let current = script.generation()?;
    for queued in [stop, answer] {
        let stale = Rejection::StaleWriter { current };
        assert_eq!(script.refused_commit(queued)?, stale);
    }
    Ok(())
}

pub(super) fn a_view_sees_commits_and_takes_no_lock<F: Fixture>(fixture: F) -> Outcome {
    let mut script = Script::new(fixture)?;
    let scope = script.scope.clone();
    let view = script.fixture.store().view(&scope, script.now)?;
    script.start("one")?;
    let run = Target::Run(id("one")?);
    assert_eq!(view.load(&run)?, script.load(&run)?);
    assert_eq!(view.conversations()?, script.writer()?.conversations()?);
    // The session changes hands with the view still open.
    script.restart()?;
    assert_eq!(view.load(&run)?, script.load(&run)?);
    Ok(())
}

pub(super) fn a_conversation_id_is_used_once<F: Fixture>(fixture: F) -> Outcome {
    let mut script = Script::new(fixture)?;
    let create = Transition::CreateConversation {
        conversation: id("chat")?,
    };
    let exists = Rejection::ConversationExists;
    assert_eq!(script.refused(create)?, exists);
    let missing = Transition::DeleteConversation {
        conversation: id("other")?,
    };
    let unknown = Rejection::UnknownConversation;
    assert_eq!(script.refused(missing)?, unknown);
    let run = begin("none", Head(0))?;
    assert_eq!(script.refused(run)?, Rejection::UnknownRun);
    Ok(())
}

pub(super) fn a_second_hold_keeps_the_first_reason<F: Fixture>(fixture: F) -> Outcome {
    let mut script = Script::new(fixture)?;
    let reason = HoldReason::Records;
    script.commit(Transition::Hold { reason })?;
    let before = script.load(&Target::Session)?;
    script.commit(Transition::Hold {
        reason: HoldReason::HeadChanged,
    })?;
    assert_eq!(
        script.load(&Target::Session)?,
        before,
        "the first reason stays"
    );
    script.restart()?;
    let create = Transition::CreateConversation {
        conversation: id("other")?,
    };
    assert_eq!(script.refused(create)?, Rejection::Held { reason });
    Ok(())
}

pub(super) fn entries_come_in_pages<F: Fixture>(fixture: F) -> Outcome {
    let mut script = Script::new(fixture)?;
    script.start("one")?;
    for head in 0..12 {
        script.respond("one", &[])?;
        script.commit(advance("one", Head(head))?)?;
    }
    let chat = id("chat")?;
    let heads = |after, limit, script: &mut Script<F>| -> Result<Vec<Head>, super::Failure> {
        let entries = script.writer()?.entries(&chat, Head(after), limit)?;
        Ok(entries.into_iter().map(|e| e.header.head).collect())
    };
    assert_eq!(heads(0, 2, &mut script)?, [Head(1), Head(2)]);
    assert_eq!(heads(8, 3, &mut script)?, [Head(9), Head(10), Head(11)]);
    assert_eq!(heads(11, 9, &mut script)?, [Head(12)]);
    assert!(heads(12, 9, &mut script)?.is_empty());
    Ok(())
}

pub(super) fn scopes_do_not_share_anything<F: Fixture>(fixture: F) -> Outcome {
    let mut script = Script::new(fixture)?;
    script.start("one")?;
    let other = script.fixture.store().create(&scope("other")?)?;
    assert!(other.conversations()?.is_empty());
    assert_eq!(other.load(&Target::Run(id("one")?))?.run, None);
    other.close()?;
    Ok(())
}
