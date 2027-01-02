//! What one provider keeps hidden in a conversation reaches no other, nor
//! another account of the same provider.

use {
    super::{
        DriverFixture, finished,
        outside::{
            Account, BACKUP, HOME, NOTE, NOW, PRIVATE, Place, Reply, Session, driver, private,
            prompt,
        },
        told, with_edit,
    },
    crate::durable::{
        DriveError, Driven, Outcome as RunOutcome,
        conformance::{
            Failure, Outcome,
            script::{body, id},
        },
        submit,
    },
    moonkit_harness::{StateError, Turn},
    moonkit_llm::{ChatMessage, Error},
};

/// The same name, model and history scope as [`HOME`].
const WORK: Account = ("main", Some("work"));
const UNKNOWN: Account = ("main", None);

/// How many messages hold hidden reasoning or metadata.
fn hidden(messages: &[ChatMessage]) -> usize {
    let hidden = messages.iter().filter(|message| {
        let ChatMessage::Assistant {
            reasoning,
            tool_calls,
            ..
        } = message
        else {
            return false;
        };
        reasoning.is_some() || tool_calls.iter().any(|call| call.metadata.is_some())
    });
    hidden.count()
}

/// How many prompts still hold what the application hid there.
fn notes(messages: &[ChatMessage]) -> usize {
    let noted = messages
        .iter()
        .filter(|message| format!("{message:?}").contains(NOTE));
    noted.count()
}

fn with_note(turn: &mut Turn) {
    turn.messages = vec![ChatMessage::user(format!("{NOTE}please"))];
}

/// Runs another prompt and returns the messages of each request.
async fn next<F: DriverFixture>(
    place: &Place<F>,
    session: &Session<F>,
    run: &str,
    (main, backup): (Account, Option<Account>),
) -> Result<Vec<(String, Vec<ChatMessage>)>, Failure> {
    submit(session, prompt(session, run, body("next"))?, id(run)?, NOW).await?;
    let before = place.outside.sent().len();
    let mut host = place.host(run)?;
    host.main = main;
    host.backup = backup;
    host.change_turn = with_note;
    finished(&driver::<F>(session, run)?.drive(&host).await?)?;
    let sent = place.outside.sent().into_iter().skip(before);
    Ok(sent.map(|sent| (sent.to, sent.messages)).collect())
}

fn only<const N: usize>(
    sent: Vec<(String, Vec<ChatMessage>)>,
) -> Result<[(String, Vec<ChatMessage>); N], Failure> {
    sent.try_into()
        .map_err(|sent: Vec<_>| format!("{} requests", sent.len()).into())
}

/// `reader` sees `answers` with hidden parts, all its own, and `noted`
/// prompts with what the application hid there.
#[track_caller]
fn assert_sees(messages: &[ChatMessage], reader: Account, answers: usize, noted: usize) {
    assert_eq!(hidden(messages), answers);
    assert_eq!(notes(messages), noted);
    let text = format!("{messages:?}");
    let own = text.matches(&private(reader)).count();
    assert_eq!(text.matches(PRIVATE).count(), own);
    assert_eq!(own > 0, answers > 0);
}

/// Only the prompt of this run holds a note.
#[track_caller]
fn assert_portable(messages: &[ChatMessage]) {
    assert_sees(messages, UNKNOWN, 0, 1);
    assert!(
        messages
            .last()
            .is_some_and(|last| notes(std::slice::from_ref(last)) == 1)
    );
    // The ids on the wire were the last provider's too.
    let told = told(messages);
    assert_eq!(told.len(), 3);
    assert!(!told.iter().any(|(id, _)| ["a", "b", "c"].contains(id)));
}

pub(super) async fn another_provider_sees_no_private_history<F: DriverFixture>(
    fixture: F,
) -> Outcome {
    for (name, other) in [("provider", ("other", HOME.1)), ("account", WORK)] {
        let (place, session) = Place::new(&fixture, name, with_edit).await?;
        let mut host = place.host("one")?;
        host.change_turn = with_note;
        finished(&driver::<F>(&session, "one")?.drive(&host).await?)?;

        // The same one gets all of it back, also after a restart.
        session.abandon().await;
        let session = place.open().await?;
        let [(_, same)] = only(next(&place, &session, "two", (HOME, None)).await?)?;
        assert_sees(&same, HOME, 2, 2);
        assert_eq!(told(&same).len(), 3);

        let [(_, messages)] = only(next(&place, &session, "three", (other, None)).await?)?;
        assert_portable(&messages);
        let [(_, messages)] = only(next(&place, &session, "four", (other, None)).await?)?;
        assert_sees(&messages, other, 1, 2);
        // Everything the first one hid is still there for it.
        let [(_, messages)] = only(next(&place, &session, "five", (HOME, None)).await?)?;
        assert_sees(&messages, HOME, 3, 3);
    }
    Ok(())
}

/// Like [`with_edit`], but the third request is refused.
fn refused_later(before: usize, messages: &[ChatMessage]) -> Reply {
    match before {
        2 => Reply::Fail(Error::NotSent),
        _ => with_edit(before, messages),
    }
}

pub(super) async fn a_fallback_sees_no_private_history<F: DriverFixture>(fixture: F) -> Outcome {
    for (name, backup) in [("provider", BACKUP), ("account", WORK)] {
        let (place, session) = Place::new(&fixture, name, refused_later).await?;
        let mut host = place.host("one")?;
        host.change_turn = with_note;
        finished(&driver::<F>(&session, "one")?.drive(&host).await?)?;

        let sent = next(&place, &session, "two", (HOME, Some(backup))).await?;
        let [(main, kept), (to, portable)] = only(sent)?;
        assert_eq!((main.as_str(), to.as_str()), ("main", backup.0));
        assert_sees(&kept, HOME, 2, 2);
        assert_portable(&portable);

        // The backup alone gets its answer back, and the notes of no prompt
        // that was for the first one.
        let [(_, messages)] = only(next(&place, &session, "three", (backup, None)).await?)?;
        assert_sees(&messages, backup, 1, 1);
        let [(_, messages)] = only(next(&place, &session, "four", (HOME, None)).await?)?;
        assert_sees(&messages, HOME, 2, 3);
    }
    Ok(())
}

/// Who answered is known after a restart in the middle of its batch, whether
/// the run then goes on or is stopped.
pub(super) async fn a_restart_keeps_who_answered<F: DriverFixture>(fixture: F) -> Outcome {
    for backup in [BACKUP, WORK] {
        for stopped in [false, true] {
            let name = format!("{}-{stopped}", backup.0);
            let (place, session) = Place::new(&fixture, &name, |before, messages| match before {
                0 | 2 => Reply::Fail(Error::NotSent),
                _ => with_edit(before, messages),
            })
            .await?;
            let mut host = place.host("one")?;
            host.backup = Some(backup);
            host.change_turn = with_note;
            place.outside.hang_in(&["b"]);
            place.die_when_reached(session, &host).await?;
            place.outside.hang_in(&[]);

            let session = place.open().await?;
            let driver = driver::<F>(&session, "one")?;
            if stopped {
                driver.stop().await?;
            }
            // The batch of the backup is saved, and its answer.
            driver.drive(&host).await?;
            let sent = next(&place, &session, "two", (backup, None)).await?;
            let kept = sent.first().map(|(_, messages)| hidden(messages));
            let answers = 2 - usize::from(stopped);
            assert_eq!(kept, Some(answers), "{name}");
            let sent = next(&place, &session, "three", (HOME, None)).await?;
            // It only ever got the first prompt and this one.
            for (_, messages) in &sent {
                assert_sees(messages, HOME, 0, 2);
            }
        }
    }
    Ok(())
}

/// Driving the run with a provider it cannot continue with sends nothing.
async fn assert_refused<F: DriverFixture>(
    place: &Place<F>,
    session: &Session<F>,
    main: Account,
) -> Outcome {
    let sent = place.outside.sent().len();
    let begun = place.outside.begun();
    let mut host = place.host("one")?;
    host.main = main;
    let refused = driver::<F>(session, "one")?.drive(&host).await;
    let Err(DriveError::Runner(moonkit_harness::Error::State(StateError::Destination {
        slot: 0,
        ..
    }))) = refused
    else {
        return Err(format!("not refused: {refused:?}").into());
    };
    assert_eq!(place.outside.sent().len(), sent);
    assert_eq!(place.outside.begun(), begun);
    Ok(())
}

/// The state of a batch cannot be made portable, so only the account that
/// answered may continue it.
pub(super) async fn a_resumed_batch_stays_with_its_account<F: DriverFixture>(
    fixture: F,
) -> Outcome {
    let (place, session) = Place::new(&fixture, "session", |before, messages| match before {
        1 => Reply::Fail(Error::NotSent),
        _ => with_edit(before, messages),
    })
    .await?;
    let mut host = place.host("one")?;
    place.outside.hang_in(&["b"]);
    place.die_when_reached(session, &host).await?;
    place.outside.hang_in(&[]);

    let session = place.open().await?;
    for main in [WORK, UNKNOWN] {
        assert_refused(&place, &session, main).await?;
    }
    // A new fallback may take over, but sees nothing hidden.
    host.backup = Some(WORK);
    finished(&driver::<F>(&session, "one")?.drive(&host).await?)?;
    let sent = place.outside.sent();
    let sent: Vec<_> = sent.iter().map(|sent| hidden(&sent.messages)).collect();
    assert_eq!(sent, [0, 1, 0]);
    Ok(())
}

pub(super) async fn an_unknown_account_is_nobody_seen_before<F: DriverFixture>(
    fixture: F,
) -> Outcome {
    let (place, session) = Place::new(&fixture, "session", with_edit).await?;
    let mut host = place.host("one")?;
    host.main = UNKNOWN;
    host.change_turn = with_note;
    // Within one drive it stays itself.
    finished(&driver::<F>(&session, "one")?.drive(&host).await?)?;
    let sent = place.outside.sent();
    assert_eq!(sent.last().map(|sent| hidden(&sent.messages)), Some(1));
    for run in ["two", "three"] {
        let [(_, messages)] = only(next(&place, &session, run, (UNKNOWN, None)).await?)?;
        assert_portable(&messages);
    }

    // It cannot continue a batch, even one of its own, but can be stopped.
    let (place, session) = Place::new(&fixture, "batch", with_edit).await?;
    let mut host = place.host("one")?;
    host.main = UNKNOWN;
    place.outside.hang_in(&["b"]);
    place.die_when_reached(session, &host).await?;
    place.outside.hang_in(&[]);
    let session = place.open().await?;
    assert_refused(&place, &session, UNKNOWN).await?;
    let driver = driver::<F>(&session, "one")?;
    driver.stop().await?;
    let stopped = Driven::Finished(RunOutcome::Cancelled);
    assert_eq!(driver.drive(&host).await?, stopped);
    Ok(())
}
