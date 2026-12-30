//! A small app's actions, and workflows to run with them.

#![allow(clippy::panic, clippy::unwrap_used, dead_code)] // Each test file uses some.

use {
    moonkit_workflow::{
        Action, Claim, Effect, Finish, Outcome, Problem, Problems, Run, StepId, StepState,
        Template, UnixMillis, Workflow,
        actions::{Ask, Code, Notify},
    },
    serde::{Deserialize, Serialize},
    serde_json::{Value, json},
};

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case", tag = "kind")]
pub enum Act {
    Agent(Ask),
    Code(Code),
    Notify(Notify),
}

impl Act {
    fn inner(&self) -> &dyn Action {
        match self {
            Self::Agent(ask) => ask,
            Self::Code(code) => code,
            Self::Notify(notify) => notify,
        }
    }
}

impl Action for Act {
    fn templates(&self) -> Vec<&Template> {
        self.inner().templates()
    }

    fn effect(&self) -> Effect {
        self.inner().effect()
    }
}

pub fn id(text: &str) -> StepId {
    text.parse().unwrap()
}

/// A step that reads.
pub fn agent(name: &str, prompt: &str) -> Value {
    json!({ "id": name, "title": name, "do": { "kind": "agent", "prompt": prompt } })
}

/// A step that acts.
pub fn notify(name: &str, text: &str) -> Value {
    json!({ "id": name, "title": name, "do": { "kind": "notify", "text": text } })
}

pub fn question(name: &str, value: &str) -> Value {
    json!({ "id": name, "title": name, "if": { "value": value, "is": "not-empty" } })
}

/// `"a > b"`, or `"a yes> b"`.
pub fn link(text: &str) -> Value {
    let (from, to) = text.split_once("> ").unwrap();
    match from.split_once(' ') {
        Some((from, "")) | Some((from, " ")) => json!({ "from": from, "to": to }),
        Some((from, when)) => json!({ "from": from, "to": to, "when": when }),
        None => json!({ "from": from, "to": to }),
    }
}

pub fn draft(steps: &[Value], links: &[&str]) -> Value {
    let links = links.iter().map(|text| link(text)).collect::<Vec<_>>();
    json!({ "title": "Test", "steps": steps, "links": links })
}

pub fn workflow(steps: &[Value], links: &[&str]) -> Workflow<Act> {
    serde_json::from_value(draft(steps, links)).unwrap()
}

pub fn problems(steps: &[Value], links: &[&str]) -> Vec<Problem> {
    let draft: moonkit_workflow::Draft<Act> = serde_json::from_value(draft(steps, links)).unwrap();
    let problems: Problems = Workflow::try_from(draft).unwrap_err();
    problems.list().to_vec()
}

/// Find, ask, then sum and tell, or say.
pub fn morning() -> Workflow<Act> {
    workflow(
        &[
            agent("find", "Find {{input.what}}"),
            question("new", "find.issues"),
            agent("sum", "Sum {{find.issues}}"),
            notify("tell", "{{sum.text}}"),
            notify("say", "Nothing new"),
        ],
        &["find > new", "new yes> sum", "sum > tell", "new no> say"],
    )
}

/// Does what is claimed with `work` until nothing more can be, and names the
/// steps it did.
pub fn drive(run: &mut Run<Act>, work: impl Fn(&str) -> Finish) -> (Vec<String>, Option<Outcome>) {
    let mut did = Vec::new();
    for now in 0..1000 {
        let step = match run.claim(UnixMillis(now)) {
            Claim::Act { step, .. } => step.clone(),
            Claim::Settled(_) => continue,
            Claim::Waiting | Claim::Unknown(_) => return (did, None),
            Claim::Ended(outcome) => return (did, Some(outcome)),
        };
        did.push(step.to_string());
        run.finish(&step, work(step.as_str()), UnixMillis(now))
            .unwrap();
    }
    panic!("the run never ends");
}

pub fn state<'a>(run: &'a Run<Act>, step: &str) -> &'a StepState {
    &run.steps()[&id(step)]
}

/// Two issues from `find`, and a text from the others.
pub fn answers(step: &str) -> Finish {
    Finish::Done(match step {
        "find" => json!({ "issues": ["one", "two"] }),
        _ => json!({ "text": step }),
    })
}
