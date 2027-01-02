//! Tools that are more than one call: a child agent, and a lazy catalog.

use {
    super::{
        DID_NOT_RUN, DriverFixture, finished, next_run, one,
        outside::{Place, Reply, chat, driver, outcome_of, results, trace},
        reviews, told, with_edit,
    },
    crate::durable::{
        Driven, Evidence, FoundOut, Outcome as RunOutcome, Review, RunHost,
        conformance::{Failure, Outcome},
    },
    moonkit_harness::{Delegation, ToolCatalog},
    moonkit_llm::ChatMessage,
    serde_json::json,
};

fn is_child(messages: &[ChatMessage]) -> bool {
    matches!(messages.first(), Some(ChatMessage::System { .. }))
}

/// The child edits something and dies waiting for its second answer.
fn with_child(before: usize, messages: &[ChatMessage]) -> Reply {
    match (is_child(messages), results(messages)) {
        (false, 0) => Reply::Calls(&[("s", "spawn_agent"), ("c", "edit")]),
        (true, 0) => Reply::Calls(&[("e", "edit")]),
        (true, _) if before == 2 => Reply::Hang,
        _ => Reply::Text("done"),
    }
}

pub(super) async fn a_child_is_one_uncertain_action<F: DriverFixture>(fixture: F) -> Outcome {
    for again in [false, true] {
        let name = format!("again-{again}");
        let (place, session) = Place::new(&fixture, &name, with_child).await?;
        let mut host = place.host("one")?;
        host.delegation = Some(Delegation {
            allowed_tools: vec!["edit".into()],
            ..Delegation::default()
        });
        place.die_when_reached(session, &host).await?;
        // Both of its requests and its edit are part of the one open action.
        let sent = place.outside.sent();
        assert_eq!(sent.len(), 3);
        for request in sent.iter().skip(1) {
            assert_eq!(
                (&request.saved, &request.open[..]),
                (&None, &["s".into()][..])
            );
        }
        assert_eq!(place.outside.ended(), ["moonkit-child-1:e"]);

        let session = place.open().await?;
        let driver = driver::<F>(&session, "one")?;
        let mut action = None;
        for _ in 0..2 {
            let [Review::Effect(effect)] = one(reviews(driver.drive(&host).await?)?)? else {
                return Err("the child must wait".into());
            };
            assert_eq!(effect.action.tool(), "spawn_agent");
            action = Some(effect);
        }
        assert_eq!(place.outside.sent().len(), 3);

        let action = action.ok_or("no action")?;
        let found = match again {
            true => FoundOut::NotDone,
            false => FoundOut::Done(outcome_of("s")),
        };
        driver.resolve(&action, found, Evidence::Person).await?;
        finished(&driver.drive(&host).await?)?;
        let messages = chat(&session).await?;
        let [("s", child), ("c", _)] = told(&messages)[..] else {
            return Err(format!("unpaired: {messages:?}").into());
        };
        let (requests, ended, answer): (_, &[&str], _) = match again {
            // A new child, which shares no id with the first.
            true => (6, &["moonkit-child-1:e", "moonkit-child-2:e", "c"], "done"),
            false => (4, &["moonkit-child-1:e", "c"], "did"),
        };
        assert!(child.contains(answer), "{child}");
        assert_eq!(place.outside.sent().len(), requests);
        assert_eq!(place.outside.ended(), ended);
    }
    Ok(())
}

/// Finds one tool, then uses it and finds another in the batch that dies.
fn with_search(_: usize, messages: &[ChatMessage]) -> Reply {
    match results(messages) {
        0 => Reply::Calls(&[("edit", "tool_search")]),
        1 => Reply::Calls(&[("a", "edit"), ("read", "tool_search"), ("c", "edit")]),
        4 => Reply::Calls(&[("d", "read")]),
        _ => Reply::Text("done"),
    }
}

fn catalog() -> Result<ToolCatalog, Failure> {
    let mut catalog = ToolCatalog::default();
    for name in ["edit", "read"] {
        let schema = json!({"name": name, "parameters": {"type": "object"}});
        catalog.register_public(schema)?;
    }
    Ok(catalog)
}

pub(super) async fn lazy_tools_stay_found<F: DriverFixture>(fixture: F) -> Outcome {
    let (whole, session) = Place::new(&fixture, "whole", with_search).await?;
    let mut host = whole.host("one")?;
    host.catalog = Some(catalog()?);
    let driven = driver::<F>(&session, "one")?.drive(&host).await?;
    let expected = trace(&session, &whole.outside, driven).await?;

    let (place, session) = Place::new(&fixture, "cut", with_search).await?;
    let mut host = place.host("one")?;
    host.catalog = Some(catalog()?);
    place.outside.hang_in(&["c"]);
    place.die_when_reached(session, &host).await?;
    place.outside.hang_in(&[]);

    let session = place.open().await?;
    let driver = driver::<F>(&session, "one")?;
    let [Review::Effect(edit)] = one(reviews(driver.drive(&host).await?)?)? else {
        return Err("the edit must wait".into());
    };
    let done = FoundOut::Done(outcome_of("c"));
    driver.resolve(&edit, done, Evidence::Person).await?;
    let driven = driver.drive(&host).await?;
    assert_eq!(trace(&session, &place.outside, driven).await?, expected);
    assert_eq!(place.outside.begun(), ["a", "c", "d"]);
    let tools = |place: &Place<F>| -> Vec<Vec<String>> {
        let sent = place.outside.sent().into_iter();
        sent.map(|request| request.tools).collect()
    };
    assert_eq!(tools(&place), tools(&whole));
    let counts = tools(&place).iter().map(Vec::len).collect::<Vec<_>>();
    assert_eq!(counts, [1, 2, 3, 3]);
    Ok(())
}

/// A stopped batch is paired the same way with a lazy catalog.
pub(super) async fn a_lazy_run_can_be_stopped<F: DriverFixture>(fixture: F) -> Outcome {
    let (place, session) = Place::new(&fixture, "session", with_search).await?;
    let mut host = place.host("one")?;
    host.catalog = Some(catalog()?);
    place.outside.hang_in(&["a"]);
    place.die_when_reached(session, &host).await?;

    let session = place.open().await?;
    let driver = driver::<F>(&session, "one")?;
    driver.stop().await?;
    driver.drive(&host as &dyn RunHost).await?;
    let messages = chat(&session).await?;
    let [("edit", _), ("a", _), ("read", read), ("c", c)] = told(&messages)[..] else {
        return Err(format!("unpaired: {messages:?}").into());
    };
    assert!(
        read.contains(DID_NOT_RUN) && c.contains(DID_NOT_RUN),
        "{read} {c}"
    );
    // Its edit still waits for an answer.
    assert_eq!(reviews(next_run(&place, &session).await?)?.len(), 1);
    Ok(())
}

/// The same as after a crash, though the session stays open.
pub(super) async fn a_read_dropped_with_its_driver_runs_again<F: DriverFixture>(
    fixture: F,
) -> Outcome {
    for stopped in [false, true] {
        let name = format!("stopped-{stopped}");
        let (place, session) = Place::new(&fixture, &name, with_edit).await?;
        let host = place.host("one")?;
        let driver = driver::<F>(&session, "one")?;
        place.outside.hang_in(&["b"]);
        tokio::select! {
            biased;
            driven = driver.drive(&host) => return Err(format!("{driven:?}").into()),
            () = place.outside.reached.notified() => {},
        }
        place.outside.hang_in(&[]);
        if stopped {
            driver.stop().await?;
        }
        let driven = driver.drive(&host).await?;
        let messages = chat(&session).await?;
        let [("a", _), ("b", b), ("c", _)] = told(&messages)[..] else {
            return Err(format!("unpaired: {messages:?}").into());
        };
        if stopped {
            assert_eq!(driven, Driven::Finished(RunOutcome::Cancelled));
            assert_eq!(place.outside.begun(), ["a", "b"]);
            continue;
        }
        finished(&driven)?;
        assert!(b.contains("did\":\"b"), "{b}");
        assert_eq!(place.outside.begun(), ["a", "b", "b", "c"]);
        assert_eq!(place.outside.sent().len(), 2);
    }
    Ok(())
}

/// The journal kept the last edit, but the reset lost its arguments.
pub(super) async fn a_lost_intent_still_gets_its_result<F: DriverFixture>(fixture: F) -> Outcome {
    let (place, session) = Place::new(&fixture, "session", with_edit).await?;
    let host = place.host("one")?;
    place.outside.hang_in(&["a"]);
    let worker = driver::<F>(&session, "one")?;
    let mark = tokio::select! {
        biased;
        driven = worker.drive(&host) => return Err(format!("{driven:?}").into()),
        mark = async {
            place.outside.reached.notified().await;
            let mark = fixture.mark(&place.scope);
            place.outside.hang_in(&["c"]);
            place.outside.reached.notified().await;
            mark
        } => mark,
    };
    drop(worker);
    session.abandon().await;
    fixture.hard_reset(&place.scope, mark);
    place.outside.hang_in(&[]);

    let session = place.open().await?;
    let driver = driver::<F>(&session, "one")?;
    let mut lost = false;
    for review in reviews(driver.drive(&host).await?)? {
        match review {
            Review::Held { .. } => driver.release().await?,
            Review::Unconfirmed => driver.confirm_run().await?,
            Review::Attempt(_) => return Err("the response was saved".into()),
            Review::Effect(effect) => {
                let call = effect.action.target().unwrap_or_default();
                lost |= call == "c" && session.evidence(effect.id.clone()).await?.is_none();
                let done = FoundOut::Done(outcome_of(call));
                driver.resolve(&effect, done, Evidence::Person).await?;
            },
        }
    }
    assert!(lost);
    finished(&driver.drive(&host).await?)?;
    let messages = chat(&session).await?;
    let [("a", a), ("b", _), ("c", c)] = told(&messages)[..] else {
        return Err(format!("unpaired: {messages:?}").into());
    };
    assert!(
        a.contains("did\":\"a") && c.contains("did\":\"c"),
        "{a} {c}"
    );
    let begun = place.outside.begun();
    for edit in ["a", "c"] {
        assert_eq!(begun.iter().filter(|call| *call == edit).count(), 1);
    }
    Ok(())
}
