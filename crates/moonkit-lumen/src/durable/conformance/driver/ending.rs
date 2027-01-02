//! Runs that end while something is under way: cancelled by their host, or
//! out of time.

use {
    super::{
        DID_NOT_RUN, DriverFixture, MAY_HAVE_RUN, finished, hangs_once, next_run, one,
        outside::{
            Model, NOW, Place, Reply, TOOL_TIMEOUT, chat, commit, driver, outcome_of, results,
            saved_run,
        },
        reviews, told, with_edit,
    },
    crate::durable::{
        AttemptOutcome, Driven, Driver, Evidence, Failure as RunFailure, FoundOut, Head,
        HoldReason, Outcome as RunOutcome, Payload, Replay, Review, RunId, Target, Transition,
        conformance::{
            Failure, Outcome,
            script::{USAGE, accepted, begin, id, intent},
        },
    },
    moonkit_harness::Delivery,
    moonkit_llm::ChatMessage,
    std::sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
};

const DEADLINE: Driven = Driven::Finished(RunOutcome::Failed(RunFailure::Deadline));
const CANCELLED: Driven = Driven::Finished(RunOutcome::Cancelled);

pub(super) async fn a_cancelled_request_ends_the_run<F: DriverFixture>(fixture: F) -> Outcome {
    let (place, session) = Place::new(&fixture, "session", hangs_once).await?;
    let host = place.host("one")?;
    let driver = driver::<F>(&session, "one")?;
    let (driven, ()) = tokio::join!(driver.drive(&host), async {
        place.outside.reached.notified().await;
        place.outside.cancel.notify_one();
    });
    assert_eq!(driven?, CANCELLED);
    assert_eq!(driver.drive(&host).await?, CANCELLED);
    assert_eq!(place.outside.sent().len(), 1);
    finished(&next_run(&place, &session).await?)?;
    Ok(())
}

/// Unlike a stop, this drops the tool, so nobody knows how far it got.
pub(super) async fn a_cancelled_tool_stays_uncertain<F: DriverFixture>(fixture: F) -> Outcome {
    let (place, session) = Place::new(&fixture, "session", with_edit).await?;
    let host = place.host("one")?;
    place.outside.hang_in(&["a"]);
    let driver = driver::<F>(&session, "one")?;
    let (driven, ()) = tokio::join!(driver.drive(&host), async {
        place.outside.reached.notified().await;
        place.outside.cancel.notify_one();
    });
    assert_eq!(driven?, CANCELLED);
    left_uncertain(&place, &session).await
}

/// The turn ends while the first intent is being saved, so nothing ran and
/// nothing holds up the next run.
pub(super) async fn a_call_cancelled_before_it_starts_did_not_run<F: DriverFixture>(
    fixture: F,
) -> Outcome {
    let (place, session) = Place::new(&fixture, "session", with_edit).await?;
    let host = place.host("one")?;
    let (commits, outside) = (AtomicUsize::new(0), place.outside.clone());
    // The driver asks for the time right before each commit: of the request,
    // its response and the intent.
    let clock = Arc::new(move || {
        if commits.fetch_add(1, Ordering::Relaxed) + 1 == 3 {
            outside.cancel.notify_one();
        }
        NOW
    });
    let driver = Driver::new(session.clone(), id("one")?, clock);
    assert_eq!(driver.drive(&host).await?, CANCELLED);
    assert!(place.outside.begun().is_empty());
    assert!(session.load(Target::Session).await?.effects.is_empty());
    ensure_told(&chat(&session).await?)?;
    finished(&next_run(&place, &session).await?)?;
    Ok(())
}

/// The first edit was dropped: history says so, and it holds up the next run.
async fn left_uncertain<F: DriverFixture>(
    place: &Place<F>,
    session: &super::outside::Session<F>,
) -> Result<(), Failure> {
    assert!(place.outside.ended().is_empty());
    let messages = chat(session).await?;
    let [("a", a), ("b", b), ("c", c)] = told(&messages)[..] else {
        return Err(format!("unpaired: {messages:?}").into());
    };
    assert!(a.contains(MAY_HAVE_RUN), "{a}");
    assert!(
        b.contains(DID_NOT_RUN) && c.contains(DID_NOT_RUN),
        "{b} {c}"
    );

    let [Review::Effect(edit)] = one(reviews(next_run(place, session).await?)?)? else {
        return Err("the edit must wait".into());
    };
    assert_eq!(place.outside.sent().len(), 1);
    let driver = driver::<F>(session, "two")?;
    let found = FoundOut::NotDone;
    driver.resolve(&edit, found, Evidence::Person).await?;
    finished(&driver.drive(&place.host("two")?).await?)?;
    assert_eq!(place.outside.begun(), ["a"]);
    Ok(())
}

/// An answer about the lost request could not buy the run more time.
pub(super) async fn a_deadline_during_a_request_ends_the_run<F: DriverFixture>(
    fixture: F,
) -> Outcome {
    let (place, session) = Place::new(&fixture, "session", hangs_once).await?;
    let mut host = place.host("one")?;
    host.change_turn = |turn| turn.limits.timeout = Some(TOOL_TIMEOUT);
    let driver = driver::<F>(&session, "one")?;
    let (driven, ()) = tokio::join!(driver.drive(&host), async {
        place.outside.reached.notified().await;
        place.outside.pass(TOOL_TIMEOUT);
    });
    assert_eq!(driven?, DEADLINE);
    assert!(driver.ask_again(1).await.is_err());
    assert_eq!(driver.drive(&host).await?, DEADLINE);
    assert_eq!(place.outside.sent().len(), 1);
    finished(&next_run(&place, &session).await?)?;
    Ok(())
}

pub(super) async fn a_deadline_during_an_edit_ends_the_run<F: DriverFixture>(
    fixture: F,
) -> Outcome {
    let (place, session) = Place::new(&fixture, "session", with_edit).await?;
    let mut host = place.host("one")?;
    host.change_turn = |turn| turn.limits.timeout = Some(TOOL_TIMEOUT);
    place.outside.hang_in(&["a"]);
    let driver = driver::<F>(&session, "one")?;
    let (driven, ()) = tokio::join!(driver.drive(&host), async {
        place.outside.reached.notified().await;
        place.outside.pass(TOOL_TIMEOUT);
    });
    assert_eq!(driven?, DEADLINE);
    left_uncertain(&place, &session).await
}

pub(super) async fn a_run_out_of_time_keeps_what_ran<F: DriverFixture>(fixture: F) -> Outcome {
    let (place, session) = Place::new(&fixture, "session", with_edit).await?;
    let mut host = place.host("one")?;
    host.change_turn = |turn| turn.limits.timeout = Some(TOOL_TIMEOUT);
    place.outside.hang_in(&["b"]);
    let driver = driver::<F>(&session, "one")?;
    let (driven, ()) = tokio::join!(driver.drive(&host), async {
        place.outside.reached.notified().await;
        place.outside.pass(TOOL_TIMEOUT);
    });
    assert_eq!(driven?, DEADLINE);
    let messages = chat(&session).await?;
    let [("a", a), ("b", _), ("c", c)] = told(&messages)[..] else {
        return Err(format!("unpaired: {messages:?}").into());
    };
    assert!(a.contains("did\":\"a"), "{a}");
    assert!(c.contains(DID_NOT_RUN), "{c}");
    assert_eq!(saved_run(&session, "one").await?.attempts, 1);
    Ok(())
}

/// The first edit ended and the account was removed before the next one.
pub(super) async fn a_stop_needs_no_provider<F: DriverFixture>(fixture: F) -> Outcome {
    for main in [
        ("other", Some("home")),
        ("main", Some("work")),
        ("main", None),
    ] {
        let name = format!("session-{}-{}", main.0, main.1.unwrap_or("unknown"));
        let (place, session) = Place::new(&fixture, &name, with_edit).await?;
        place.outside.hang_in(&["c"]);
        place.die_when_reached(session, &place.host("one")?).await?;
        place.outside.hang_in(&[]);

        let session = place.open().await?;
        let mut host = place.host("one")?;
        host.main = main;
        let driver = driver::<F>(&session, "one")?;
        driver.stop().await?;
        assert_eq!(driver.drive(&host).await?, CANCELLED);
        let messages = chat(&session).await?;
        let [("a", a), ("b", b), ("c", c)] = told(&messages)[..] else {
            return Err(format!("unpaired: {messages:?}").into());
        };
        assert!(
            a.contains("did\":\"a") && b.contains("did\":\"b"),
            "{a} {b}"
        );
        assert!(c.contains(MAY_HAVE_RUN), "{c}");
        assert_eq!(place.outside.sent().len(), 1);
        assert_eq!(place.outside.begun(), ["a", "b", "c"]);
    }
    Ok(())
}

/// Another version saved the run, which this one cannot read.
pub(super) async fn a_stop_needs_no_readable_state<F: DriverFixture>(fixture: F) -> Outcome {
    let (place, session) = Place::new(&fixture, "session", with_edit).await?;
    let unreadable = Payload::new(u32::MAX, "from another version");
    let mut response = accepted(&["a", "b"])?;
    response.state = Some(unreadable.clone());
    let mut intent = intent("e1", Replay::Never)?;
    intent.evidence = unreadable;
    let run = id::<RunId>("one")?;
    for transition in [
        begin("one", Head::default())?,
        Transition::RecordAttempt {
            run: run.clone(),
            attempt: 1,
            outcome: AttemptOutcome::Responded(response),
        },
        Transition::IntendTool {
            run,
            task: id("a")?,
            intent,
        },
    ] {
        commit(&session, transition).await?;
    }
    session.abandon().await;

    let session = place.open().await?;
    let host = place.host("one")?;
    let driver_one = driver::<F>(&session, "one")?;
    driver_one.stop().await?;
    assert_eq!(driver_one.drive(&host).await?, CANCELLED);
    assert!(chat(&session).await?.is_empty());

    // Nothing starts before a look at the session, and at the edit.
    let [Review::Held { reason, .. }, Review::Effect(_)] = one(driver_one.review(&host).await?)?
    else {
        return Err("the session must be held".into());
    };
    assert_eq!(reason, HoldReason::Records);
    driver_one.release().await?;
    let [Review::Effect(edit)] = one(reviews(next_run(&place, &session).await?)?)? else {
        return Err("the edit must wait".into());
    };
    assert!(place.outside.sent().is_empty());
    let driver = driver::<F>(&session, "two")?;
    let done = FoundOut::Done(outcome_of("a"));
    driver.resolve(&edit, done, Evidence::Person).await?;
    finished(&driver.drive(&place.host("two")?).await?)?;
    Ok(())
}

/// The provider is done and was paid, so there is nothing to review.
pub(super) async fn an_empty_answer_ends_the_run<F: DriverFixture>(fixture: F) -> Outcome {
    fn says_nothing_first(before: usize, _: &[ChatMessage]) -> Reply {
        match before {
            0 => Reply::Text(""),
            _ => Reply::Text("done"),
        }
    }
    for (name, delivery) in [("stream", Delivery::Stream), ("whole", Delivery::Complete)] {
        let (place, session) = Place::new(&fixture, name, says_nothing_first).await?;
        let mut host = place.host("one")?;
        host.change_turn = match delivery {
            Delivery::Stream => |_| {},
            Delivery::Complete => |turn| turn.delivery = Delivery::Complete,
        };
        let driven = driver::<F>(&session, "one")?.drive(&host).await?;
        let failed = RunOutcome::Failed(RunFailure::Provider);
        assert_eq!(driven, Driven::Finished(failed));
        assert_eq!(saved_run(&session, "one").await?.usage, USAGE);
        assert_eq!(place.outside.sent().len(), 1);
        finished(&next_run(&place, &session).await?)?;
    }
    Ok(())
}

/// The worker saved that no time is left and died before it noticed.
pub(super) async fn a_stop_needs_no_time<F: DriverFixture>(fixture: F) -> Outcome {
    for stopped in [true, false] {
        let name = format!("stopped-{stopped}");
        let (place, session) = Place::new(&fixture, &name, with_edit).await?;
        let mut host = place.host("one")?;
        host.change_turn = |turn| {
            turn.limits.timeout = Some(TOOL_TIMEOUT);
            turn.limits.max_parallel_tools = 2;
        };
        place.outside.hang_in(&["a", "c"]);
        let worker = driver::<F>(&session, "one")?;
        tokio::select! {
            biased;
            driven = worker.drive(&host) => return Err(format!("{driven:?}").into()),
            late = async {
                place.outside.until_begun(&["a", "c"]).await;
                // The first edit ends too late while the last one still runs.
                place.outside.skip(TOOL_TIMEOUT);
                place.outside.hang_in(&["c"]);
                place.until_recorded("a").await
            } => late?,
        }
        drop(worker);
        session.abandon().await;
        place.outside.hang_in(&[]);

        let session = place.open().await?;
        let driver = driver::<F>(&session, "one")?;
        if !stopped {
            // No time is left, whoever asks.
            let [Review::Effect(edit)] = one(reviews(driver.drive(&host).await?)?)? else {
                return Err("the edit must wait".into());
            };
            let done = FoundOut::Done(outcome_of("c"));
            driver.resolve(&edit, done, Evidence::Person).await?;
            assert_eq!(driver.drive(&host).await?, DEADLINE);
            assert_eq!(place.outside.sent().len(), 1);
            continue;
        }
        driver.stop().await?;
        assert_eq!(driver.drive(&host).await?, CANCELLED);
        let messages = chat(&session).await?;
        let [("a", a), ("b", b), ("c", c)] = told(&messages)[..] else {
            return Err(format!("unpaired: {messages:?}").into());
        };
        assert!(
            a.contains("did\":\"a") && b.contains("did\":\"b"),
            "{a} {b}"
        );
        assert!(c.contains(MAY_HAVE_RUN), "{c}");
        // Two at a time start in any order.
        let mut begun = place.outside.begun();
        begun.sort();
        assert_eq!(begun, ["a", "b", "c"]);
    }
    Ok(())
}

/// Nothing ran yet, but the person saw the response, so the next request has
/// it too: the stopped prompt, the response and a result for every call.
pub(super) async fn a_run_stopped_after_its_first_response_stays_in_history<F: DriverFixture>(
    fixture: F,
) -> Outcome {
    for restarted in [false, true] {
        let name = format!("restarted-{restarted}");
        let (place, mut session) = Place::new(&fixture, &name, with_edit).await?;
        let host = place.host("one")?;
        place.outside.ask_about(Some("a"));
        if restarted {
            place.die_when_reached(session, &host).await?;
            session = place.open().await?;
            let driver = driver::<F>(&session, "one")?;
            driver.stop().await?;
            assert_eq!(driver.drive(&host).await?, CANCELLED);
        } else {
            let driver = driver::<F>(&session, "one")?;
            let (driven, stopped) = tokio::join!(driver.drive(&host), async {
                place.outside.reached.notified().await;
                driver.stop().await
            });
            stopped?;
            assert_eq!(driven?, CANCELLED);
        }
        place.outside.ask_about(None);
        assert!(place.outside.begun().is_empty());
        let stopped = chat(&session).await?;
        ensure_told(&stopped)?;

        finished(&next_run(&place, &session).await?)?;
        let sent = place.outside.sent();
        assert_eq!(sent.len(), 2);
        let next = sent.last().map(|sent| sent.messages.as_slice());
        let next = next.unwrap_or_default();
        assert_eq!(next.get(..stopped.len()), Some(stopped.as_slice()));
        assert_eq!(
            next.get(stopped.len()..),
            Some(&[ChatMessage::user("please")][..])
        );
    }
    Ok(())
}

/// The prompt, its response and that none of the three calls ran.
fn ensure_told(messages: &[ChatMessage]) -> Result<(), Failure> {
    assert_eq!(messages.first(), Some(&ChatMessage::user("please")));
    let Some(ChatMessage::Assistant { tool_calls, .. }) = messages.get(1) else {
        return Err(format!("no response: {messages:?}").into());
    };
    let calls = tool_calls.iter().map(|call| call.id.as_str());
    assert_eq!(calls.collect::<Vec<_>>(), ["a", "b", "c"]);
    let results = told(messages);
    let ids = results.iter().map(|(id, _)| *id);
    assert_eq!(ids.collect::<Vec<_>>(), ["a", "b", "c"]);
    assert!(results.iter().all(|(_, text)| text.contains(DID_NOT_RUN)));
    assert_eq!(messages.len(), 5);
    Ok(())
}

fn hangs_after_batch(_: usize, messages: &[ChatMessage]) -> Reply {
    match results(messages) {
        0 => Reply::Calls(&[("a", "edit")]),
        _ => Reply::Hang,
    }
}

/// The answer was given up on after all the time there was. Asking again,
/// even in another process, does not give the run that time back.
pub(super) async fn a_lost_answer_uses_up_time<F: DriverFixture>(fixture: F) -> Outcome {
    lose_an_answer(&fixture, "first", |_, _| Reply::Hang, 0).await?;
    lose_an_answer(&fixture, "later", hangs_after_batch, 1).await
}

/// Loses the answer to the request after `calls` calls.
async fn lose_an_answer<F: DriverFixture>(
    fixture: &F,
    name: &str,
    model: Model,
    calls: usize,
) -> Outcome {
    let (place, session) = Place::new(fixture, name, model).await?;
    let mut host = place.host("one")?;
    host.change_turn = |turn| turn.limits.timeout = Some(TOOL_TIMEOUT);
    let driver = Driver::new(session.clone(), id("one")?, place.clock());
    tokio::select! {
        biased;
        driven = driver.drive(&host) => return Err(format!("{driven:?}").into()),
        () = place.outside.reached.notified() => {},
    }
    place.outside.skip(TOOL_TIMEOUT);
    let [Review::Attempt(attempt)] = one(reviews(driver.drive(&host).await?)?)? else {
        return Err("the request must wait".into());
    };
    driver.ask_again(attempt.number).await?;
    drop(driver);
    session.abandon().await;

    let session = place.open().await?;
    let mut host = place.host("one")?;
    // No limits are saved before the first response.
    host.change_turn = |turn| turn.limits.timeout = Some(TOOL_TIMEOUT);
    let driver = Driver::new(session.clone(), id("one")?, place.clock());
    let driven = tokio::select! {
        biased;
        driven = driver.drive(&host) => driven?,
        () = place.outside.reached.notified() => return Err("it had time to ask".into()),
    };
    assert_eq!(driven, DEADLINE);
    assert_eq!(place.outside.sent().len(), calls + 1);
    let messages = chat(&session).await?;
    assert_eq!(told(&messages).len(), calls);
    Ok(())
}
