//! Proofs that a driven run survives its worker, over any store.
//!
//! ```ignore
//! #[tokio::test]
//! async fn runs_survive_their_worker() {
//!     conformance::driver::run(SqliteFixture::new).await;
//! }
//! ```
//!
//! A worker dies by having its future dropped at a barrier. That loses what
//! it held in memory, as a crash would. A store that can also kill a process
//! or cut the power has to prove those by itself.

mod ending;
#[cfg(test)]
mod growth;
mod outside;
mod privacy;
mod tools;

use {
    self::{
        ending::*,
        outside::{
            BACKUP, NOW, Outside, Place, Reply, TOOL_TIMEOUT, chat, cut_after, driver, outcome_of,
            prompt, results, saved_run, trace,
        },
        privacy::*,
        tools::*,
    },
    super::{
        Failure, Fixture, Outcome,
        script::{USAGE, body, id},
    },
    crate::durable::{
        Admission, Answer, Destination, DriveError, Driven, Driver, Evidence,
        Failure as RunFailure, FinalAnswer, FoundOut, Guidance, HoldReason, Outcome as RunOutcome,
        Review, Sessions, Target, submit,
    },
    futures_util::FutureExt,
    moonkit_llm::{ChatMessage, CompactionMode, Error},
    std::{future::Future, pin::Pin},
};

/// A fixture whose store async handles can own.
pub trait DriverFixture: Fixture + 'static {
    /// Handles over the same sessions as [`Fixture::store`].
    fn sessions(&self) -> Sessions<Self::Store>;
}

type Proof<F> = (
    &'static str,
    fn(F) -> Pin<Box<dyn Future<Output = Outcome>>>,
);

/// Runs every proof, each against a new fixture.
pub async fn run<F: DriverFixture>(fixture: impl Fn() -> F) {
    for (name, proof) in proofs::<F>() {
        eprintln!("driver proof: {name}");
        let outcome = proof(fixture()).await;
        assert!(outcome.is_ok(), "{name}: {outcome:?}");
    }
}

/// Lists the proofs by name, for a store that reports each as its own test.
#[must_use]
pub fn proofs<F: DriverFixture>() -> Vec<Proof<F>> {
    macro_rules! proofs {
        ($($proof:ident,)*) => {
            vec![$((stringify!($proof), |fixture| Box::pin($proof::<F>(fixture))),)*]
        };
    }
    proofs![
        // keep-sorted start
        a_batch_continues_at_the_interrupted_call,
        a_call_cancelled_before_it_starts_did_not_run,
        a_cancelled_request_ends_the_run,
        a_cancelled_tool_stays_uncertain,
        a_child_is_one_uncertain_action,
        a_deadline_during_a_request_ends_the_run,
        a_deadline_during_an_edit_ends_the_run,
        a_fallback_sees_no_private_history,
        a_finished_run_answers_its_submission_again,
        a_lazy_run_can_be_stopped,
        a_lost_answer_uses_up_time,
        a_lost_intent_still_gets_its_result,
        a_lost_request_waits_for_an_answer,
        a_read_dropped_with_its_driver_runs_again,
        a_read_that_timed_out_holds_nothing_up,
        a_reset_asks_before_the_request_repeats,
        a_reset_leaves_a_log_to_continue,
        a_restart_keeps_who_answered,
        a_resumed_batch_stays_with_its_account,
        a_run_out_of_time_keeps_what_ran,
        a_run_stopped_after_its_first_response_stays_in_history,
        a_second_driver_leaves_the_first_alone,
        a_stop_during_a_request_ends_the_run,
        a_stop_during_a_tool_lets_it_end,
        a_stop_during_an_intent_starts_nothing,
        a_stop_needs_no_provider,
        a_stop_needs_no_readable_state,
        a_stop_needs_no_time,
        a_stop_outlives_its_worker,
        a_summary_is_a_request_of_its_own,
        a_summary_lost_in_a_crash_is_made_again,
        an_empty_answer_ends_the_run,
        an_unknown_account_is_nobody_seen_before,
        another_provider_sees_no_private_history,
        every_lost_commit_can_be_recovered,
        lazy_tools_stay_found,
        retries_and_fallbacks_are_recorded_first,
        // keep-sorted end
    ]
}

fn finished(driven: &Driven) -> Result<FinalAnswer, Failure> {
    let Driven::Finished(RunOutcome::Completed(Answer::Kept { answer, .. })) = driven else {
        return Err(format!("no answer: {driven:?}").into());
    };
    Ok(FinalAnswer::read(answer)?)
}

fn reviews(driven: Driven) -> Result<Vec<Review>, Failure> {
    let Driven::Review(reviews) = driven else {
        return Err(format!("nothing to review: {driven:?}").into());
    };
    Ok(reviews)
}

fn one<const N: usize>(reviews: Vec<Review>) -> Result<[Review; N], Failure> {
    reviews
        .try_into()
        .map_err(|reviews| format!("not {N} reviews: {reviews:?}").into())
}

/// The text of each tool result, by call.
fn told(messages: &[ChatMessage]) -> Vec<(&str, &str)> {
    let told = messages.iter().filter_map(|message| match message {
        ChatMessage::Tool {
            tool_call_id,
            content,
        } => Some((tool_call_id.as_str(), content.as_str())),
        ChatMessage::System { .. } | ChatMessage::User { .. } | ChatMessage::Assistant { .. } => {
            None
        },
    });
    told.collect()
}

const DID_NOT_RUN: &str = "did not run";
const MAY_HAVE_RUN: &str = "may or may not have taken effect";

fn with_read(_: usize, messages: &[ChatMessage]) -> Reply {
    match results(messages) {
        0 => Reply::Calls(&[("a", "edit"), ("b", "read"), ("c", "read")]),
        _ => Reply::Text("done"),
    }
}

fn with_edit(_: usize, messages: &[ChatMessage]) -> Reply {
    match results(messages) {
        0 => Reply::Calls(&[("a", "edit"), ("b", "read"), ("c", "edit")]),
        _ => Reply::Text("done"),
    }
}

/// Answers the batch with too little, which makes the runner ask it to go on.
fn with_pause(before: usize, messages: &[ChatMessage]) -> Reply {
    let asked = matches!(messages.last(), Some(ChatMessage::User { .. }));
    match results(messages) {
        0 => with_edit(before, messages),
        _ if asked => Reply::Text("done"),
        _ => Reply::Text("..."),
    }
}

/// The plan's first proof: three calls, dead during the third.
async fn a_batch_continues_at_the_interrupted_call<F: DriverFixture>(fixture: F) -> Outcome {
    let models: [(&str, outside::Model); 2] = [("read", with_read), ("edit", with_edit)];
    for (third, model) in models {
        for iterations in [25, 1] {
            let guidance = Guidance {
                id: id("steer")?,
                text: "be brief".into(),
            };
            let limits: fn(&mut moonkit_harness::Turn) = match iterations {
                1 => |turn| turn.limits.max_iterations = 1,
                _ => |turn| turn.limits.max_iterations = 25,
            };

            let name = format!("whole-{third}-{iterations}");
            let (whole, session) = Place::new(&fixture, &name, model).await?;
            let mut host = whole.host("one")?;
            host.guidance = Some(guidance.clone());
            host.change_turn = limits;
            let driven = driver::<F>(&session, "one")?.drive(&host).await?;
            let expected = trace(&session, &whole.outside, driven).await?;

            let name = format!("cut-{third}-{iterations}");
            let (place, session) = Place::new(&fixture, &name, model).await?;
            let mut host = place.host("one")?;
            host.change_turn = limits;
            place.outside.hang_in(&["c"]);
            place.die_when_reached(session, &host).await?;
            assert_eq!(place.outside.ended(), ["a", "b"]);
            place.outside.hang_in(&[]);

            // Another process, with its own limits, which must not win.
            let session = place.open().await?;
            let mut host = place.host("one")?;
            host.guidance = Some(guidance);
            let driver = driver::<F>(&session, "one")?;
            let mut driven = driver.drive(&host).await?;
            if third == "edit" {
                let [Review::Effect(edit)] = one(reviews(driven)?)? else {
                    return Err("the edit must wait".into());
                };
                assert_eq!(edit.action.target(), Some("c"));
                // Asking again changes nothing.
                assert_eq!(reviews(driver.drive(&host).await?)?.len(), 1);
                assert_eq!(place.outside.begun(), ["a", "b", "c"]);
                assert_eq!(place.outside.sent().len(), 1);
                let done = FoundOut::Done(outcome_of("c"));
                driver.resolve(&edit, done, Evidence::Person).await?;
                driven = driver.drive(&host).await?;
            }

            let trace = trace(&session, &place.outside, driven).await?;
            assert_eq!(trace, expected, "{third} {iterations}");
            let steered = trace
                .entries
                .iter()
                .filter(|e| !e.header.steering.is_empty());
            assert_eq!(steered.count(), 1);
            let begun = place.outside.begun();
            let again: &[&str] = match third {
                "read" => &["a", "b", "c", "c"],
                _ => &["a", "b", "c"],
            };
            assert_eq!(begun, again);
            if iterations == 1 {
                let limit = RunOutcome::Failed(RunFailure::Limit);
                assert_eq!(trace.driven, Driven::Finished(limit));
                assert_eq!(trace.requests.len(), 1);
                continue;
            }
            assert_eq!(trace.requests.len(), 2);
            assert_eq!(finished(&trace.driven)?.usage, trace.usage);
        }
    }
    Ok(())
}

async fn a_finished_run_answers_its_submission_again<F: DriverFixture>(fixture: F) -> Outcome {
    let (place, session) = Place::new(&fixture, "session", with_edit).await?;
    // The worker dies with the answer in hand.
    let answer = driver::<F>(&session, "one")?
        .drive(&place.host("one")?)
        .await?;
    let before = trace(&session, &place.outside, answer).await?;
    session.abandon().await;
    let (sent, begun) = (place.outside.sent(), place.outside.begun());

    let session = place.open().await?;
    let admission = submit(&session, place.submission.clone(), id("again")?, NOW).await?;
    let Admission::Settled { run, outcome } = admission else {
        return Err(format!("not settled: {admission:?}").into());
    };
    assert_eq!(run, id("one")?);
    assert_eq!(finished(&Driven::Finished(outcome))?.text, "done");
    let driven = driver::<F>(&session, "one")?
        .drive(&place.host("one")?)
        .await?;
    assert_eq!(trace(&session, &place.outside, driven).await?, before);
    assert_eq!(place.outside.sent(), sent);
    assert_eq!(place.outside.begun(), begun);
    Ok(())
}

fn hangs_once(before: usize, _: &[ChatMessage]) -> Reply {
    match before {
        0 => Reply::Hang,
        _ => Reply::Text("done"),
    }
}

/// Two drivers of one session share its generation, so only the session can
/// tell that the work in flight is not a dropped one's.
async fn a_second_driver_leaves_the_first_alone<F: DriverFixture>(fixture: F) -> Outcome {
    let (place, session) = Place::new(&fixture, "session", with_edit).await?;
    let host = place.host("one")?;
    place.outside.hang_in(&["a"]);
    let (first, second) = (driver::<F>(&session, "one")?, driver::<F>(&session, "one")?);
    let (driven, refused) = tokio::join!(first.drive(&host), async {
        place.outside.reached.notified().await;
        let refused = second.drive(&host).await;
        place.outside.hang_in(&[]);
        refused
    });
    assert!(matches!(refused, Err(DriveError::Driving)), "{refused:?}");
    finished(&driven?)?;
    assert_eq!(place.outside.begun(), place.outside.ended());

    // Dropping the first lets the second continue.
    let (place, session) = Place::new(&fixture, "dropped", hangs_once).await?;
    let host = place.host("one")?;
    let first = driver::<F>(&session, "one")?;
    tokio::select! {
        biased;
        driven = first.drive(&host) => return Err(format!("{driven:?}").into()),
        () = place.outside.reached.notified() => {},
    }
    let second = driver::<F>(&session, "one")?;
    let [Review::Attempt(_)] = one(reviews(second.drive(&host).await?)?)? else {
        return Err("the request must wait".into());
    };
    Ok(())
}

async fn a_lost_request_waits_for_an_answer<F: DriverFixture>(fixture: F) -> Outcome {
    let (place, session) = Place::new(&fixture, "session", hangs_once).await?;
    let host = place.host("one")?;
    place.die_when_reached(session, &host).await?;

    let session = place.open().await?;
    let driver = driver::<F>(&session, "one")?;
    for _ in 0..2 {
        let [Review::Attempt(attempt)] = one(reviews(driver.drive(&host).await?)?)? else {
            return Err("the request must wait".into());
        };
        assert_eq!(attempt.number, 1);
    }
    assert_eq!(place.outside.sent().len(), 1);
    driver.ask_again(1).await?;
    assert_eq!(finished(&driver.drive(&host).await?)?.text, "done");
    assert_eq!(place.outside.sent().len(), 2);
    place.outside.assert_recorded_first();
    Ok(())
}

/// A later run of the same conversation.
async fn next_run<F: DriverFixture>(
    place: &Place<F>,
    session: &outside::Session<F>,
) -> Result<Driven, Failure> {
    let submission = prompt(session, "two", body("next"))?;
    submit(session, submission, id("two")?, NOW).await?;
    let host = place.host("two")?;
    Ok(driver::<F>(session, "two")?.drive(&host).await?)
}

async fn a_stop_during_a_request_ends_the_run<F: DriverFixture>(fixture: F) -> Outcome {
    let (place, session) = Place::new(&fixture, "session", hangs_once).await?;
    let host = place.host("one")?;
    let driver = driver::<F>(&session, "one")?;
    let (driven, stopped) = tokio::join!(driver.drive(&host), async {
        place.outside.reached.notified().await;
        driver.stop().await
    });
    stopped?;
    assert_eq!(driven?, Driven::Finished(RunOutcome::Cancelled));
    assert_eq!(place.outside.sent().len(), 1);
    assert!(chat(&session).await?.is_empty());
    assert_eq!(finished(&next_run(&place, &session).await?)?.text, "done");
    // The stopped prompt is not in it either.
    let sent = place.outside.sent();
    let next = sent.last().map(|sent| sent.messages.as_slice());
    assert_eq!(next, Some(&[ChatMessage::user("please")][..]));
    Ok(())
}

async fn a_stop_during_a_tool_lets_it_end<F: DriverFixture>(fixture: F) -> Outcome {
    let (place, session) = Place::new(&fixture, "session", with_edit).await?;
    let host = place.host("one")?;
    let driver = driver::<F>(&session, "one")?;
    place.outside.hang_in(&["a"]);
    let (driven, stopped) = tokio::join!(driver.drive(&host), async {
        place.outside.reached.notified().await;
        let stopped = driver.stop().await;
        place.outside.hang_in(&[]);
        stopped
    });
    stopped?;
    assert_eq!(driven?, Driven::Finished(RunOutcome::Cancelled));
    assert_eq!(place.outside.ended(), ["a"]);
    assert_eq!(place.outside.begun(), ["a"]);
    assert_eq!(place.outside.sent().len(), 1);
    assert!(session.load(Target::Session).await?.effects.is_empty());

    let messages = chat(&session).await?;
    let [("a", a), ("b", b), ("c", c)] = told(&messages)[..] else {
        return Err(format!("unpaired: {messages:?}").into());
    };
    assert!(a.contains("did\":\"a"), "{a}");
    assert!(
        b.contains(DID_NOT_RUN) && c.contains(DID_NOT_RUN),
        "{b} {c}"
    );
    assert_eq!(messages.first(), Some(&ChatMessage::user("please")));
    // The next run is told, and nothing holds it up.
    finished(&next_run(&place, &session).await?)?;
    let sent = place.outside.sent();
    assert_eq!(sent.last().map(|s| results(&s.messages)), Some(3));
    Ok(())
}

/// Stop is committed after the intent of a call but before the runner hears of
/// either, alone and while another call runs.
async fn a_stop_during_an_intent_starts_nothing<F: DriverFixture>(fixture: F) -> Outcome {
    // With two at once, the last call starts when the read is over and the
    // first edit still runs. No other commit may wait while `drive` is not
    // polled, or Stop would wait behind it.
    let alone: fn(&mut moonkit_harness::Turn) = |turn| turn.limits.max_parallel_tools = 1;
    let beside: fn(&mut moonkit_harness::Turn) = |turn| turn.limits.max_parallel_tools = 2;
    let cases = [("a", 3, alone, &[][..]), ("c", 6, beside, &["a", "b"][..])];
    for (held, commits, limits, ran) in cases {
        let mut met = false;
        for attempt in 0..100 {
            let (place, session) =
                Place::new(&fixture, &format!("{held}-{attempt}"), with_edit).await?;
            let mut host = place.host("one")?;
            host.change_turn = limits;
            place.outside.hang_in(&["a"]);
            let (clock, intending) = cut_after(commits);
            let driver = Driver::new(session.clone(), id("one")?, clock);
            let mut drive = std::pin::pin!(driver.drive(&host));
            tokio::select! {
                biased;
                driven = &mut drive => return Err(format!("{driven:?}").into()),
                () = intending.notified() => {},
            }
            if place.outside.entered().iter().any(|call| call == held) {
                // The store was so quick that the call began at once.
                continue;
            }
            met = true;
            driver.stop().await?;
            place.outside.hang_in(&[]);
            assert_eq!(drive.await?, Driven::Finished(RunOutcome::Cancelled));
            // Two intents can return in either order.
            let mut entered = place.outside.entered();
            entered.sort();
            assert_eq!(entered, ran, "{held} was held");
            assert_eq!(place.outside.ended().len(), ran.len(), "{held} was held");
            assert!(session.load(Target::Session).await?.effects.is_empty());
            let messages = chat(&session).await?;
            let told = told(&messages);
            assert_eq!(told.len(), 3);
            for (call, text) in told {
                assert_eq!(text.contains(DID_NOT_RUN), !ran.contains(&call), "{text}");
            }
            break;
        }
        assert!(met, "{held} always began at once");
    }
    Ok(())
}

async fn a_stop_outlives_its_worker<F: DriverFixture>(fixture: F) -> Outcome {
    let (place, session) = Place::new(&fixture, "session", with_edit).await?;
    let host = place.host("one")?;
    place.outside.hang_in(&["a"]);
    let driver_one = driver::<F>(&session, "one")?;
    tokio::select! {
        biased;
        driven = driver_one.drive(&host) => return Err(format!("{driven:?}").into()),
        stopped = async {
            place.outside.reached.notified().await;
            driver_one.stop().await
        } => { stopped?; },
    }
    session.abandon().await;
    place.outside.hang_in(&[]);

    let session = place.open().await?;
    let driven = driver::<F>(&session, "one")?.drive(&host).await?;
    assert_eq!(driven, Driven::Finished(RunOutcome::Cancelled));
    let messages = chat(&session).await?;
    let [("a", a), ("b", b), ("c", _)] = told(&messages)[..] else {
        return Err(format!("unpaired: {messages:?}").into());
    };
    assert!(a.contains(MAY_HAVE_RUN), "{a}");
    assert!(b.contains(DID_NOT_RUN), "{b}");

    // The next run waits for the first one's edit.
    let [Review::Effect(edit)] = one(reviews(next_run(&place, &session).await?)?)? else {
        return Err("the edit must wait".into());
    };
    assert_eq!(edit.run, id("one")?);
    assert_eq!(place.outside.sent().len(), 1);
    let driver = driver::<F>(&session, "two")?;
    driver
        .resolve(&edit, FoundOut::NotDone, Evidence::Person)
        .await?;
    finished(&driver.drive(&place.host("two")?).await?)?;
    assert_eq!(place.outside.begun(), ["a"]);
    Ok(())
}

async fn a_read_that_timed_out_holds_nothing_up<F: DriverFixture>(fixture: F) -> Outcome {
    let (place, session) = Place::new(&fixture, "session", with_edit).await?;
    let mut host = place.host("one")?;
    host.change_turn = |turn| turn.limits.tool_timeout = Some(TOOL_TIMEOUT);
    place.outside.hang_in(&["b"]);
    let driver = driver::<F>(&session, "one")?;
    let (driven, ()) = tokio::join!(driver.drive(&host), async {
        place.outside.reached.notified().await;
        place.outside.pass(TOOL_TIMEOUT);
    });
    finished(&driven?)?;
    assert_eq!(place.outside.ended(), ["a", "c"]);
    let messages = chat(&session).await?;
    let told = told(&messages);
    assert!(
        told.iter()
            .any(|(id, text)| *id == "b" && text.contains("timed out"))
    );
    Ok(())
}

async fn a_reset_asks_before_the_request_repeats<F: DriverFixture>(fixture: F) -> Outcome {
    let (place, session) = Place::new(&fixture, "session", hangs_once).await?;
    let host = place.host("one")?;
    let mark = fixture.mark(&place.scope);
    place.die_when_reached(session, &host).await?;
    fixture.hard_reset(&place.scope, mark);

    let session = place.open().await?;
    let driver = driver::<F>(&session, "one")?;
    let [Review::Held { reason, .. }, Review::Unconfirmed] =
        one(reviews(driver.drive(&host).await?)?)?
    else {
        return Err("the session must be held".into());
    };
    assert_eq!(reason, HoldReason::MayHaveLostCommits);
    driver.release().await?;
    let [Review::Unconfirmed] = one(reviews(driver.drive(&host).await?)?)? else {
        return Err("the run must wait for a choice".into());
    };
    assert_eq!(place.outside.sent().len(), 1);
    driver.confirm_run().await?;
    finished(&driver.drive(&host).await?)?;
    assert_eq!(place.outside.sent().len(), 2);
    Ok(())
}

/// A log refuses any name but its own, so both have to go back together. The
/// reset takes the second run after its first step or whole.
async fn a_reset_leaves_a_log_to_continue<F: DriverFixture>(fixture: F) -> Outcome {
    for cut in [true, false] {
        let name = format!("cut-{cut}");
        let (place, session) = Place::new(&fixture, &name, with_edit).await?;
        let host = place.host("one")?;
        finished(&driver::<F>(&session, "one")?.drive(&host).await?)?;
        let before = chat(&session).await?;
        let mark = fixture.mark(&place.scope);

        if cut {
            // Its first step is in the log when it stops here.
            fn asks_again(before: usize, messages: &[ChatMessage]) -> Reply {
                match before {
                    0 => Reply::Calls(&[("d", "edit")]),
                    _ => with_edit(before, messages),
                }
            }
            let other = Outside::new(asks_again);
            other.ask_about(Some("d"));
            let mut host = place.host("two")?;
            host.outside = other.clone();
            submit(
                &session,
                prompt(&session, "two", body("next"))?,
                id("two")?,
                NOW,
            )
            .await?;
            let driver = driver::<F>(&session, "two")?;
            tokio::select! {
                biased;
                driven = driver.drive(&host) => return Err(format!("{driven:?}").into()),
                () = other.reached.notified() => {},
            }
        } else {
            finished(&next_run(&place, &session).await?)?;
        }
        assert!(chat(&session).await?.len() > before.len());
        session.abandon().await;
        fixture.hard_reset(&place.scope, mark);

        let session = place.open().await?;
        driver::<F>(&session, "one")?.release().await?;
        assert_eq!(chat(&session).await?, before);
        submit(
            &session,
            prompt(&session, "three", body("next"))?,
            id("three")?,
            NOW,
        )
        .await?;
        let host = place.host("three")?;
        finished(&driver::<F>(&session, "three")?.drive(&host).await?)?;
        let after = chat(&session).await?;
        assert_eq!(after.get(..before.len()), Some(before.as_slice()));
        assert_eq!(after.len(), before.len() + 2);
    }
    Ok(())
}

async fn retries_and_fallbacks_are_recorded_first<F: DriverFixture>(fixture: F) -> Outcome {
    for (name, backup, to) in [("retry", false, "main"), ("fallback", true, "backup")] {
        let (place, session) = Place::new(&fixture, name, |before, _| match before {
            0 => Reply::Fail(Error::NotSent),
            _ => Reply::Text("done"),
        })
        .await?;
        let mut host = place.host("one")?;
        host.backup = backup.then_some(BACKUP);
        let driven = driver::<F>(&session, "one")?.drive(&host).await?;
        finished(&driven)?;
        place.outside.assert_recorded_first();
        let sent = place.outside.sent();
        let sent = sent.iter().map(|s| (s.to.as_str(), s.saved.clone()));
        let expected = [("main", 1), (to, 2)].map(|(to, number)| {
            let destination = Destination(format!("{to}/model"));
            (to, Some((number, destination)))
        });
        assert_eq!(sent.collect::<Vec<_>>(), expected);
        assert_eq!(saved_run(&session, "one").await?.attempts, 2);
    }
    Ok(())
}

fn summarized(turn: &mut moonkit_harness::Turn) {
    turn.compaction.mode = CompactionMode::LlmReplace;
    turn.messages = (0..40)
        .map(|n| ChatMessage::user(format!("message {n}")))
        .collect();
}

async fn a_summary_is_a_request_of_its_own<F: DriverFixture>(fixture: F) -> Outcome {
    let (place, session) = Place::new(&fixture, "session", |before, _| match before {
        0 => Reply::Fail(Error::ContextLengthExceeded),
        1 => Reply::Text("a summary"),
        _ => Reply::Text("done"),
    })
    .await?;
    let mut host = place.host("one")?;
    host.change_turn = summarized;
    let answer = finished(&driver::<F>(&session, "one")?.drive(&host).await?)?;
    place.outside.assert_recorded_first();
    assert_eq!(place.outside.sent().len(), 3);
    let twice = USAGE.saturating_add(&USAGE);
    assert_eq!(answer.usage, twice);
    assert_eq!(saved_run(&session, "one").await?.usage, twice);
    Ok(())
}

/// Nothing is uncertain then, so nobody is asked, and both are paid for.
async fn a_summary_lost_in_a_crash_is_made_again<F: DriverFixture>(fixture: F) -> Outcome {
    for attempt in 0..100 {
        let name = format!("session-{attempt}");
        let (place, session) = Place::new(&fixture, &name, |before, _| match before {
            0 | 2 => Reply::Fail(Error::ContextLengthExceeded),
            1 | 3 => Reply::Text("a summary"),
            _ => Reply::Text("done"),
        })
        .await?;
        let mut host = place.host("one")?;
        host.change_turn = summarized;
        // A request and its refusal, the summary, its response and the step
        // after.
        let (clock, cut) = cut_after(5);
        let worker = Driver::new(session.clone(), id("one")?, clock);
        tokio::select! {
            biased;
            driven = worker.drive(&host) => return Err(format!("{driven:?}").into()),
            () = cut.notified() => {},
        }
        drop(worker);
        session.abandon().await;

        let session = place.open().await?;
        if saved_run(&session, "one").await?.attempts > 2 {
            // The store was so quick that the next request began at once.
            continue;
        }
        assert_eq!(place.outside.sent().len(), 2);
        let answer = finished(&driver::<F>(&session, "one")?.drive(&host).await?)?;
        place.outside.assert_recorded_first();
        assert_eq!(place.outside.sent().len(), 5);
        let twice = USAGE.saturating_add(&USAGE);
        assert_eq!(answer.usage, twice);
        let run = saved_run(&session, "one").await?;
        assert_eq!(run.usage, twice.saturating_add(&USAGE));
        return Ok(());
    }
    Err("the next request always began at once".into())
}

/// Kills the worker around each of its commits in turn. A person who knows
/// what really happened answers every review.
async fn every_lost_commit_can_be_recovered<F: DriverFixture>(fixture: F) -> Outcome {
    let (whole, session) = Place::new(&fixture, "whole", with_pause).await?;
    let driven = driver::<F>(&session, "one")?
        .drive(&whole.host("one")?)
        .await?;
    let expected = trace(&session, &whole.outside, driven).await?;
    assert_eq!(expected.requests.len(), 3);
    let mut cuts = 0;
    loop {
        cuts += 1;
        let name = format!("cut-{cuts}");
        let (place, session) = Place::new(&fixture, &name, with_pause).await?;
        let host = place.host("one")?;
        let (clock, cut) = cut_after(cuts);
        let worker = Driver::new(session.clone(), id("one")?, clock);
        let survived = tokio::select! {
            biased;
            () = cut.notified() => false,
            driven = worker.drive(&host) => {
                driven?;
                // A quick store can get through before the cut is seen.
                cut.notified().now_or_never().is_none()
            },
        };
        drop(worker);
        session.abandon().await;
        if survived {
            break;
        }

        let session = place.open().await?;
        let driver = driver::<F>(&session, "one")?;
        let mut asked = 0;
        let driven = loop {
            let found = match driver.drive(&host).await? {
                Driven::Review(found) => found,
                over @ (Driven::Finished(_) | Driven::Parked(_)) => break over,
            };
            for review in found {
                match review {
                    Review::Attempt(attempt) => {
                        asked += 1;
                        driver.ask_again(attempt.number).await?;
                    },
                    Review::Effect(effect) => {
                        let call = effect.action.target().unwrap_or_default();
                        let found = match place.outside.ended().iter().any(|ended| ended == call) {
                            true => FoundOut::Done(outcome_of(call)),
                            false => FoundOut::NotDone,
                        };
                        driver.resolve(&effect, found, Evidence::Person).await?;
                    },
                    Review::Held { .. } | Review::Unconfirmed => {
                        return Err(format!("no reset happened: {review:?}").into());
                    },
                }
            }
        };
        assert_eq!(finished(&driven)?.text, "done", "cut {cuts}");
        assert_eq!(chat(&session).await?, expected.messages, "cut {cuts}");
        place.outside.assert_recorded_first();
        // Only what a person agreed to is requested twice.
        let sent = place.outside.sent().len();
        assert!(sent <= 3 + asked, "{sent} requests after cut {cuts}");
        let ended = place.outside.ended();
        for edit in ["a", "c"] {
            let times = ended.iter().filter(|call| *call == edit).count();
            assert_eq!(times, 1, "{edit} after cut {cuts}");
        }
    }
    // Three requests, three calls of two commits, a step and the end.
    assert!(cuts > 10, "only {cuts} commits were cut");
    Ok(())
}
