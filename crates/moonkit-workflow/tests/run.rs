//! A run from its start to its end, and through what can go wrong.

#![allow(clippy::unwrap_used)] // Helpers outside #[test] functions.

mod common;

use {
    common::{Act, agent, answers, drive, id, morning, notify, question, state, workflow},
    moonkit_workflow::{
        Claim, Error, Finish, Outcome, Run, StepState, UnixMillis, ValueError, Workflow,
    },
    serde_json::{Value, json},
};

fn started() -> Run<Act> {
    Run::new(morning(), json!({ "what": "issues" }))
}

#[test]
fn one_branch_runs_and_the_other_is_skipped() {
    let mut run = started();
    let (did, outcome) = drive(&mut run, answers);
    assert_eq!(did, ["find", "sum", "tell"]);
    assert_eq!(outcome, Some(Outcome::Done));
    assert_eq!(state(&run, "say"), &StepState::Skipped);

    let mut quiet = started();
    let (did, _) = drive(&mut quiet, |_| Finish::Done(json!({ "issues": [] })));
    assert_eq!(did, ["find", "say"]);
    assert_eq!(state(&quiet, "tell"), &StepState::Skipped);
}

#[test]
fn branches_meet_again_whichever_was_followed() {
    let steps = [
        agent("s", "x"),
        question("q", "s"),
        agent("y", "x"),
        agent("n", "x"),
        agent("end", "x"),
    ];
    let links = ["s > q", "q yes> y", "q no> n", "y > end", "n > end"];
    let mut run = Run::new(workflow(&steps, &links), Value::Null);
    let (did, _) = drive(&mut run, |_| Finish::Done(json!("x")));
    assert_eq!(did, ["s", "y", "end"]);
}

#[test]
fn steps_side_by_side_can_run_at_once() {
    let steps = ["s", "l", "r", "end"].map(|name| agent(name, "x"));
    let links = ["s > l", "s > r", "l > end", "r > end"];
    let mut run = Run::new(workflow(&steps, &links), Value::Null);
    let now = UnixMillis(1);
    let done = || Finish::Done(Value::Null);
    assert!(matches!(run.claim(now), Claim::Act { step, .. } if *step == id("s")));
    assert_eq!(run.claim(now), Claim::Waiting);
    run.finish(&id("s"), done(), now).unwrap();
    assert!(matches!(run.claim(now), Claim::Act { step, .. } if *step == id("l")));
    assert!(matches!(run.claim(now), Claim::Act { step, .. } if *step == id("r")));
    run.finish(&id("l"), done(), now).unwrap();
    assert_eq!(run.claim(now), Claim::Waiting);
    run.finish(&id("r"), done(), now).unwrap();
    assert!(matches!(run.claim(now), Claim::Act { step, .. } if *step == id("end")));
}

#[test]
fn a_failed_step_ends_the_run_once_the_others_are_finished() {
    let steps = ["l", "r", "after"].map(|name| agent(name, "x"));
    let mut run = Run::new(workflow(&steps, &["r > after"]), Value::Null);
    let now = UnixMillis(1);
    run.claim(now);
    run.claim(now);
    run.finish(&id("l"), Finish::Failed("no".to_owned()), now)
        .unwrap();
    assert_eq!(run.claim(now), Claim::Waiting);
    run.finish(&id("r"), Finish::Done(Value::Null), now)
        .unwrap();
    assert_eq!(run.claim(now), Claim::Ended(Outcome::Failed(id("l"))));
    assert_eq!(state(&run, "after"), &StepState::Waiting);
}

#[test]
fn a_question_about_what_is_not_there_fails() {
    let mut run = started();
    let (did, outcome) = drive(&mut run, |_| Finish::Done(json!({ "typo": 1 })));
    assert_eq!((did.len(), outcome), (1, Some(Outcome::Failed(id("new")))));
    assert!(
        matches!(state(&run, "new"), StepState::QuestionFailed { why: ValueError::Missing(reference), .. } if reference.to_string() == "find.issues")
    );
}

#[test]
fn a_stopped_run_starts_nothing_more() {
    let mut run = started();
    run.claim(UnixMillis(1));
    run.stop(UnixMillis(2));
    assert_eq!(run.claim(UnixMillis(3)), Claim::Waiting);
    run.finish(&id("find"), answers("find"), UnixMillis(4))
        .unwrap();
    assert_eq!(run.claim(UnixMillis(5)), Claim::Ended(Outcome::Stopped));
}

/// Saves and reads the run after every change, as an app that quits at any
/// moment would: it ends the same, and does no step twice.
#[test]
fn a_run_goes_on_after_a_quit_between_any_two_steps() {
    let mut run = started();
    let mut did = Vec::new();
    let outcome = loop {
        run = serde_json::from_str(&serde_json::to_string(&run).unwrap()).unwrap();
        assert!(run.recover().is_empty(), "nothing was running");
        let step = match run.claim(UnixMillis(7)) {
            Claim::Act { step, .. } => step.clone(),
            Claim::Settled(_) => continue,
            Claim::Ended(outcome) => break outcome,
            Claim::Waiting | Claim::Unknown(_) => panic!("it stalled"),
        };
        run.finish(&step, answers(step.as_str()), UnixMillis(8))
            .unwrap();
        did.push(step.to_string());
    };
    assert_eq!(
        (did, outcome),
        (
            vec!["find".into(), "sum".into(), "tell".into()],
            Outcome::Done
        )
    );
}

#[test]
fn a_quit_during_a_step_repeats_one_that_reads_and_asks_about_one_that_acts() {
    let mut run = started();
    run.claim(UnixMillis(1));
    assert_eq!(run.recover(), [id("find")]);
    assert_eq!(state(&run, "find"), &StepState::Waiting);

    let one = workflow(&[notify("tell", "x"), agent("after", "x")], &[
        "tell > after",
    ]);
    let mut run = Run::new(one, Value::Null);
    run.claim(UnixMillis(1));
    assert_eq!(run.recover(), [id("tell")]);
    assert_eq!(run.claim(UnixMillis(2)), Claim::Unknown(&id("tell")));

    run.resolve(&id("tell"), Finish::Done(Value::Null), UnixMillis(3))
        .unwrap();
    assert!(matches!(run.claim(UnixMillis(4)), Claim::Act { step, .. } if *step == id("after")));
}

#[test]
fn a_step_is_finished_once() {
    let mut run = started();
    let done = || Finish::Done(Value::Null);
    let now = UnixMillis(1);
    assert_eq!(
        run.finish(&id("find"), done(), now),
        Err(Error::NotRunning(id("find")))
    );
    assert_eq!(
        run.finish(&id("gone"), done(), now),
        Err(Error::NoStep(id("gone")))
    );
    run.claim(now);
    assert_eq!(
        run.resolve(&id("find"), done(), now),
        Err(Error::NotUnknown(id("find")))
    );
    run.finish(&id("find"), done(), now).unwrap();
    assert_eq!(
        run.finish(&id("find"), done(), now),
        Err(Error::NotRunning(id("find")))
    );
}

/// The steps a run from `from` does again.
fn again(run: &Run<Act>, workflow: Workflow<Act>, from: &str) -> Vec<String> {
    let mut run = run.again(workflow, &id(from)).unwrap();
    drive(&mut run, answers).0
}

#[test]
fn a_run_from_a_step_keeps_what_was_before_it() {
    let mut run = started();
    drive(&mut run, answers);
    assert_eq!(again(&run, morning(), "sum"), ["sum", "tell"]);
    assert_eq!(again(&run, morning(), "find"), ["find", "sum", "tell"]);
    assert_eq!(
        run.again(morning(), &id("gone")),
        Err(Error::NoStep(id("gone")))
    );
}

#[test]
fn a_run_from_a_step_does_an_edited_step_before_it_again() {
    let mut run = started();
    drive(&mut run, answers);
    let mut draft = morning().into_draft();
    draft.steps[2].title = "Sum better".to_owned();
    assert_eq!(again(&run, draft.try_into().unwrap(), "tell"), [
        "sum", "tell"
    ]);
}

#[test]
fn a_run_from_a_step_never_repeats_an_unknown_one_by_itself() {
    let steps = [notify("send", "x"), agent("other", "x")];
    let mut run = Run::new(workflow(&steps, &[]), Value::Null);
    drive(&mut run, |step| match step {
        "send" => Finish::Unknown,
        _ => Finish::Failed("no".to_owned()),
    });
    let mut next = run.again(workflow(&steps, &[]), &id("other")).unwrap();
    assert_eq!(drive(&mut next, answers), (vec!["other".to_owned()], None));
    assert_eq!(next.claim(UnixMillis(9)), Claim::Unknown(&id("send")));
    // Asking for that step itself is a person's answer.
    assert_eq!(again(&run, workflow(&steps, &[]), "send"), [
        "send", "other"
    ]);
}

#[test]
fn a_saved_run_that_does_not_fit_its_workflow_is_refused() {
    let saved = serde_json::to_value(started()).unwrap();
    let refused = |step: &str, state: Value| {
        let mut saved = saved.clone();
        saved["steps"][step] = state;
        serde_json::from_value::<Run<Act>>(saved)
            .unwrap_err()
            .to_string()
    };
    assert!(refused("gone", json!({ "state": "waiting" })).contains("'gone'"));
    assert!(
        refused(
            "find",
            json!({ "state": "answered", "at": 1, "branch": "yes" })
        )
        .contains("'find'")
    );
    assert!(refused("new", json!({ "state": "running", "since": 1 })).contains("'new'"));
}

/// What apps have on disk. A change here needs a way to read the old form.
#[test]
fn the_saved_form_of_a_step_stays_as_it_is() {
    let states = [
        json!({ "state": "waiting" }),
        json!({ "state": "running", "since": 1 }),
        json!({ "state": "done", "since": 1, "until": 2, "result": { "text": "x" } }),
        json!({ "state": "answered", "at": 1, "branch": "no" }),
        json!({ "state": "failed", "since": 1, "until": 2, "why": "x" }),
        json!({ "state": "skipped" }),
        json!({ "state": "unknown", "since": 1 }),
    ];
    for saved in states {
        let state: StepState = serde_json::from_value(saved.clone()).unwrap();
        assert_eq!(serde_json::to_value(state).unwrap(), saved);
    }
}

#[test]
fn running_actions_must_be_settled_before_any_restart() {
    let flow = workflow(&[notify("send", "x"), agent("other", "x")], &[]);
    let mut run = Run::new(flow.clone(), Value::Null);
    run.claim(UnixMillis(1));
    for from in ["send", "other"] {
        assert_eq!(
            run.again(flow.clone(), &id(from)),
            Err(Error::StillRunning(id("send")))
        );
    }
    run.recover();
    let next = run.again(flow, &id("other")).unwrap();
    assert_eq!(state(&next, "send"), &StepState::Unknown {
        since: UnixMillis(1)
    });
    let saved = serde_json::to_string(&next).unwrap();
    assert_eq!(serde_json::from_str::<Run<Act>>(&saved).unwrap(), next);
}

#[test]
fn an_unresolved_action_cannot_be_replaced_or_lost_by_an_edit() {
    let other = agent("other", "x");
    let mut run = Run::new(
        workflow(&[notify("send", "x"), other.clone()], &[]),
        Value::Null,
    );
    run.claim(UnixMillis(1));
    run.recover();
    for edited in [
        vec![question("send", "input"), other.clone()],
        vec![notify("send", "different"), other.clone()],
        vec![other],
    ] {
        let flow = workflow(&edited, &[]);
        assert_eq!(
            run.again(flow, &id("other")),
            Err(Error::Unresolved(id("send")))
        );
    }
}

#[test]
fn failed_questions_keep_their_cause_and_old_messages_can_reopen() {
    let mut q = question("q", "input");
    q["if"]["is"] = json!({"above":1});
    let mut run = Run::new(workflow(&[q], &[]), json!("text"));
    let now = UnixMillis(1);
    assert_eq!(run.claim(now), Claim::Settled(&id("q")));
    let mut saved = serde_json::to_value(&run).unwrap();
    let mut reopened: Run<Act> = serde_json::from_value(saved.clone()).unwrap();
    assert_eq!(state(&reopened, "q"), &StepState::QuestionFailed {
        at: now,
        why: ValueError::NotANumber("input".parse().unwrap())
    });
    assert_eq!(reopened.claim(now), Claim::Ended(Outcome::Failed(id("q"))));
    saved["steps"]["q"] = json!({"state":"failed","since":1,"until":1,"why":"old message"});
    let mut legacy: Run<Act> = serde_json::from_value(saved).unwrap();
    assert_eq!(legacy.claim(now), Claim::Ended(Outcome::Failed(id("q"))));
}

#[test]
fn an_uncertain_send_cannot_outlive_its_approval() {
    let steps = [
        agent("check", "x"),
        question("allow", "check"),
        notify("send", "x"),
        notify("publish", "x"),
    ];
    let flow = workflow(&steps, &[
        "check > allow",
        "allow yes> send",
        "send > publish",
    ]);
    let mut run = Run::new(flow.clone(), Value::Null);
    let (did, _) = drive(&mut run, |step| {
        if step == "send" {
            Finish::Unknown
        } else {
            answers(step)
        }
    });
    assert_eq!(did, ["check", "send"]);
    for from in ["check", "allow"] {
        assert_eq!(
            run.again(flow.clone(), &id(from)),
            Err(Error::Unresolved(id("send")))
        );
    }
    let changed = workflow(&steps, &[
        "check > allow",
        "allow no> send",
        "send > publish",
    ]);
    assert_eq!(
        run.again(changed.clone(), &id("publish")),
        Err(Error::Unresolved(id("send")))
    );
    // Asking to retry the send still respects its edited incoming link.
    assert!(again(&run, changed, "send").is_empty());
    run.resolve(&id("send"), Finish::Done(Value::Null), UnixMillis(9))
        .unwrap();
    let mut retry = run.again(flow, &id("check")).unwrap();
    let (did, outcome) = drive(&mut retry, |_| Finish::Done(Value::Null));
    assert_eq!(did, ["check"]);
    assert_eq!(outcome, Some(Outcome::Done));
    assert_eq!(state(&retry, "publish"), &StepState::Skipped);
}

#[test]
fn saved_steps_must_have_been_reachable_and_questions_must_match() {
    let mut saved = serde_json::to_value(started()).unwrap();
    let mut skipped = saved.clone();
    skipped["steps"]["find"] = json!({"state":"skipped"});
    assert!(serde_json::from_value::<Run<Act>>(skipped).is_err());
    saved["steps"]["new"] = json!({"state":"answered","at":1,"branch":"yes"});
    let restore = |value: &Value| serde_json::from_value::<Run<Act>>(value.clone());
    assert!(restore(&saved).is_err());
    saved["steps"]["find"] = json!({"state":"done","since":0,"until":1,"result":{"issues":[]}});
    assert!(restore(&saved).is_err());
    saved["steps"]["new"]["branch"] = json!("no");
    assert!(restore(&saved).is_ok());
    saved["steps"]["sum"] = json!({"state":"running","since":2});
    assert!(restore(&saved).is_err());
    saved["steps"]["sum"] = json!({"state":"skipped"});
    assert!(restore(&saved).is_ok());
    saved["steps"]["say"] = json!({"state":"skipped"});
    assert!(restore(&saved).is_err());
}

#[test]
fn a_saved_join_requires_every_predecessor_even_if_one_link_was_followed() {
    let steps = [notify("join", "x"), agent("left", "x"), agent("right", "x")];
    let flow = workflow(&steps, &["left > join", "right > join"]);
    let mut run = Run::new(flow.clone(), Value::Null);
    drive(&mut run, answers);
    let mut saved = run.steps().clone();
    saved.insert(id("right"), StepState::Waiting);
    assert_eq!(
        Run::restore(flow, Value::Null, saved, None),
        Err(Error::Saved(id("join")))
    );
}
