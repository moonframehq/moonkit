//! What is refused before it runs, and what is not.

#![allow(clippy::panic, clippy::unwrap_used, clippy::wildcard_enum_match_arm)] // Helpers outside #[test] functions.

mod common;

use {
    common::{Act, agent, draft, id, morning, notify, problems, question, workflow},
    moonkit_workflow::{Change, Draft, MAX_STEPS, Problem, Workflow},
    serde_json::{Value, json},
};

#[test]
fn a_workflow_survives_being_saved() {
    let saved = serde_json::to_value(morning()).unwrap();
    assert_eq!(
        saved["steps"][1]["if"],
        json!({ "value": "find.issues", "is": "not-empty" })
    );
    assert_eq!(saved["links"][0], json!({ "from": "find", "to": "new" }));
    assert_eq!(
        serde_json::from_value::<Workflow<Act>>(saved).unwrap(),
        morning()
    );
}

#[test]
fn every_problem_with_the_links_is_told_at_once() {
    let steps = [
        agent("a", "x"),
        agent("a", "x"),
        question("q", "a"),
        agent("b", "x"),
    ];
    let found = problems(&steps, &[
        "a > nowhere",
        "a > b",
        "a > b",
        "q > b",
        "a yes> q",
    ]);
    let (a, b, q) = (id("a"), id("b"), id("q"));
    assert_eq!(found, [
        Problem::SameId(a.clone()),
        Problem::LinkToNothing {
            from: a.clone(),
            to: id("nowhere"),
            missing: id("nowhere")
        },
        Problem::SameLink {
            from: a.clone(),
            to: b.clone()
        },
        Problem::NoBranch {
            from: q.clone(),
            to: b
        },
        Problem::NeedlessBranch { from: a, to: q },
    ]);
}

#[test]
fn a_circle_is_refused_and_names_a_step_in_it() {
    let steps = ["end", "a", "b", "c"].map(|name| agent(name, "x"));
    let found = problems(&steps, &["a > b", "b > c", "c > b", "c > end"]);
    assert!(
        matches!(&found[..], [Problem::Cycle(step)] if ["b", "c"].contains(&step.as_str())),
        "{found:?}"
    );
    assert_eq!(problems(&steps[..1], &["end > end"]), [Problem::Cycle(id(
        "end"
    ))]);
}

#[test]
fn nothing_and_too_much_are_refused() {
    assert_eq!(problems(&[], &[]), [Problem::NoSteps]);
    let many = (0..=MAX_STEPS)
        .map(|n| agent(&format!("s{n}"), "x"))
        .collect::<Vec<_>>();
    assert_eq!(problems(&many, &[]), [Problem::TooManySteps]);
}

/// The steps whose reference is refused as one that may not have run.
fn unsure(steps: &[Value], links: &[&str]) -> Vec<String> {
    let maybe = |problem: Problem| match problem {
        Problem::ReferenceToMaybe { step, .. } => step.to_string(),
        other => panic!("{other}"),
    };
    problems(steps, links).into_iter().map(maybe).collect()
}

#[test]
fn a_step_cannot_use_a_result_that_may_not_be_there() {
    // Not linked, after it, itself, and from the other branch.
    assert_eq!(unsure(&[agent("a", "x"), agent("b", "{{a}}")], &[]), ["b"]);
    assert_eq!(
        unsure(&[agent("a", "{{b}}"), agent("b", "x")], &["a > b"]),
        ["a"]
    );
    assert_eq!(unsure(&[agent("a", "{{a}}")], &[]), ["a"]);
    let forked = [
        agent("s", "x"),
        question("q", "s"),
        agent("y", "x"),
        agent("n", "{{y}}"),
    ];
    assert_eq!(unsure(&forked, &["s > q", "q yes> y", "q no> n"]), ["n"]);
}

#[test]
fn where_branches_meet_only_what_both_did_can_be_used() {
    let steps = |uses: &str| {
        [
            agent("s", "x"),
            question("q", "s"),
            agent("y", "x"),
            agent("n", "x"),
            agent("end", uses),
        ]
    };
    let links = ["s > q", "q yes> y", "q no> n", "y > end", "n > end"];
    workflow(&steps("{{s}}"), &links);
    assert_eq!(unsure(&steps("{{y}}"), &links), ["end"]);
}

#[test]
fn where_steps_side_by_side_meet_each_can_be_used() {
    let steps = [
        agent("s", "x"),
        agent("l", "x"),
        agent("r", "x"),
        agent("end", "{{l}} {{r}}"),
    ];
    workflow(&steps, &["s > l", "s > r", "l > end", "r > end"]);
    // Side by side is not before.
    let steps = [agent("s", "x"), agent("l", "x"), agent("r", "{{l}}")];
    assert_eq!(unsure(&steps, &["s > l", "s > r"]), ["r"]);
}

#[test]
fn steps_after_the_same_answer_can_be_used_where_they_meet() {
    let steps = [
        agent("s", "x"),
        question("q", "s"),
        agent("l", "x"),
        agent("r", "x"),
        agent("end", "{{l}} {{r}}"),
    ];
    workflow(&steps, &[
        "s > q", "q yes> l", "q yes> r", "l > end", "r > end",
    ]);
}

#[test]
fn a_reference_needs_a_step_with_a_result() {
    let steps = [
        agent("s", "x"),
        question("q", "s"),
        agent("a", "{{q}} {{gone.text}}"),
    ];
    let found = problems(&steps, &["s > q", "q yes> a"]);
    assert!(matches!(&found[..], [
        Problem::ReferenceToQuestion { .. },
        Problem::ReferenceToNothing { .. },
    ]));
    assert_eq!(
        found[1].to_string(),
        "step 'a' uses 'gone.text', and there is no such step"
    );
}

#[test]
fn a_mistake_in_the_json_is_said_in_words() {
    let read = |value: Value| {
        serde_json::from_value::<Draft<Act>>(value)
            .unwrap_err()
            .to_string()
    };
    assert!(read(draft(&[agent("a", "{{find")], &[])).contains("no '}}'"));
    assert!(read(draft(&[agent("a", "{{ }}")], &[])).contains("not a reference"));
    assert!(read(draft(&[agent("Input", "x")], &[])).contains("cannot name a step"));
    assert!(read(draft(&[agent("input", "x")], &[])).contains("cannot name a step"));
    let unknown = json!({ "id": "a", "title": "a", "do": { "kind": "fly" } });
    assert!(read(draft(&[unknown], &[])).contains("fly"));
}

#[test]
fn the_steps_an_edit_changed_are_known() {
    let mut draft = morning().into_draft();
    draft.steps.retain(|step| step.id != id("say"));
    draft.links.retain(|link| link.to != id("say"));
    draft.steps[0].title = "Look".to_owned();
    let extra = workflow(&[notify("extra", "x")], &[]).into_draft();
    draft.steps.extend(extra.steps);
    let changes = Workflow::try_from(draft).unwrap().changes_since(&morning());
    assert_eq!(changes.into_iter().collect::<Vec<_>>(), [
        (id("extra"), Change::Added),
        (id("find"), Change::Changed),
        (id("say"), Change::Removed),
    ]);
}

#[test]
fn independent_roots_and_their_results_are_ready_at_a_join() {
    let steps = [
        agent("l", "x"),
        agent("r", "x"),
        agent("end", "{{l}} {{r}}"),
    ];
    workflow(&steps, &["l > end", "r > end"]);
    let steps = [
        agent("l", "x"),
        question("q", "input"),
        agent("r", "x"),
        agent("end", "{{l}} {{r}}"),
    ];
    assert_eq!(unsure(&steps, &["l > end", "q yes> r", "r > end"]), ["end"]);
    workflow(&steps, &["l > end", "q yes> r", "q no> r", "r > end"]);
}

#[test]
fn a_dense_workflow_at_both_limits_can_be_checked_and_reloaded() {
    use moonkit_workflow::MAX_LINKS;
    let steps = (0..MAX_STEPS)
        .map(|n| {
            agent(
                &format!("s{n}"),
                &format!("{{{{s{}}}}}", n.saturating_sub(1)),
            )
        })
        .collect::<Vec<_>>();
    let mut draft = draft(&steps, &[]);
    draft["steps"][0] = agent("s0", "x");
    let links = (1..MAX_STEPS)
        .flat_map(|gap| {
            (gap..MAX_STEPS)
                .map(move |to| json!({"from":format!("s{}",to-gap),"to":format!("s{to}")}))
        })
        .take(MAX_LINKS)
        .collect::<Vec<_>>();
    assert_eq!(links.len(), MAX_LINKS);
    draft["links"] = json!(links);
    let checked: Workflow<Act> = serde_json::from_value(draft).unwrap();
    let saved = serde_json::to_string(&checked).unwrap();
    assert_eq!(
        serde_json::from_str::<Workflow<Act>>(&saved).unwrap(),
        checked
    );
}

#[test]
fn a_step_must_supply_exactly_one_kind_of_work() {
    let ask = r#""if":{"value":"input","is":"empty"}"#;
    let act = r#""do":{"kind":"notify","text":"hello"}"#;
    for fields in [
        format!("{ask},{act}"),
        format!("{act},{ask}"),
        format!("{act},{act}"),
        format!("{ask},{ask}"),
        format!(r#""if":null,{act}"#),
        format!(r#""do":null,{ask}"#),
        r#""unexpected":true"#.to_owned(),
    ] {
        let step = format!(r#"{{"id":"a","title":"A",{fields}}}"#);
        assert!(
            serde_json::from_str::<moonkit_workflow::Step<Act>>(&step).is_err(),
            "{step}"
        );
    }
}
