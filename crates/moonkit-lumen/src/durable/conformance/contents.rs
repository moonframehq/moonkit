use {
    super::{
        Failure, Fixture, Outcome,
        script::{Script, admission, body, id},
    },
    crate::durable::{
        Attachment, Content, HoldReason, Rejection, SessionStatus, Store, StoreReader, StoreWriter,
        Submission, Target, Transition,
    },
    std::io::{Read, Write},
};

fn keep<F: Fixture>(script: &mut Script<F>, parts: &[&[u8]]) -> Result<Content, Failure> {
    let mut staged = script.writer()?.stage()?;
    for part in parts {
        staged.write_all(part)?;
    }
    Ok(script.writer()?.keep(staged)?)
}

fn read(reader: &impl StoreReader, content: Content) -> Result<Option<Vec<u8>>, Failure> {
    let Some(mut stored) = reader.content(content)? else {
        return Ok(None);
    };
    let mut bytes = Vec::new();
    stored.read_to_end(&mut bytes)?;
    Ok(Some(bytes))
}

pub(super) fn content_is_kept_by_what_it_is<F: Fixture>(fixture: F) -> Outcome {
    let mut script = Script::new(fixture)?;
    let content = Content::of(b"one two");
    assert_eq!(read(script.writer()?, content)?, None);
    let mut dropped = script.writer()?.stage()?;
    dropped.write_all(b"one two")?;
    drop(dropped);
    assert_eq!(read(script.writer()?, content)?, None);

    // Two at once, with a commit between, and the same bytes twice.
    let mut slow = script.writer()?.stage()?;
    slow.write_all(b"one ")?;
    script.start("one")?;
    let empty = keep(&mut script, &[])?;
    slow.write_all(b"two")?;
    assert_eq!(script.writer()?.keep(slow)?, content);
    assert_eq!(keep(&mut script, &[b"one", b" two"])?, content);
    assert_eq!(read(script.writer()?, content)?, Some(b"one two".to_vec()));
    assert_eq!(empty, Content::of(b""));
    assert_eq!(read(script.writer()?, empty)?, Some(Vec::new()));
    Ok(())
}

pub(super) fn a_submission_waits_for_its_content<F: Fixture>(fixture: F) -> Outcome {
    let mut script = Script::new(fixture)?;
    let large = vec![7; 300_000];
    let content = Content::of(&large);
    let mut body = body("look at this");
    body.attachments.push(Attachment {
        name: "a.png".into(),
        media_type: "image/png".into(),
        content,
    });
    let reset = script.generation()?.reset();
    let submission = Submission::freeze(id("p-one")?, id("chat")?, reset, body);
    let missing = Rejection::ContentMissing {
        contents: vec![content],
    };
    assert_eq!(script.refused(admission(&submission, "one")?)?, missing);
    keep(&mut script, &[&large])?;
    script.admit(&submission, "one")?;

    script.exit_and_reopen()?;
    script.restart()?;
    assert_eq!(read(script.writer()?, content)?, Some(large.clone()));
    let scope = script.scope.clone();
    let view = script.fixture.store().view(&scope, script.now)?;
    assert_eq!(read(&view, content)?, Some(large));
    Ok(())
}

pub(super) fn content_nobody_names_outlives_a_hold<F: Fixture>(fixture: F) -> Outcome {
    let mut script = Script::new(fixture)?;
    let content = keep(&mut script, &[b"a photo"])?;
    let mark = script.mark();
    script.reset_to(mark)?;
    goes_once_reviewed(&mut script, content, HoldReason::MayHaveLostCommits)?;

    // The records may only have been moved away, so what they named stays too.
    let content = keep(&mut script, &[b"another photo"])?;
    let mut body = body("look at this");
    body.attachments.push(Attachment {
        name: "a.png".into(),
        media_type: "image/png".into(),
        content,
    });
    let reset = script.generation()?.reset();
    let submission = Submission::freeze(id("p-one")?, id("chat")?, reset, body);
    script.admit(&submission, "one")?;
    script.kill();
    script.fixture.lose_database(&script.scope);
    script.restart()?;
    goes_once_reviewed(&mut script, content, HoldReason::DatabaseLost)
}

/// The session is held, so `content` stays until an open after the review.
fn goes_once_reviewed<F: Fixture>(
    script: &mut Script<F>,
    content: Content,
    held: HoldReason,
) -> Outcome {
    for _ in 0..2 {
        let status = script.load(&Target::Session)?.session.status;
        assert!(matches!(status, SessionStatus::Held { reason, .. } if reason == held));
        let stored = read(script.writer()?, content)?;
        assert!(stored.is_some(), "removed while held for {held:?}");
        script.exit_and_reopen()?;
    }
    script.commit(Transition::Release)?;
    assert!(read(script.writer()?, content)?.is_some());
    script.restart()?;
    assert_eq!(read(script.writer()?, content)?, None);
    Ok(())
}
