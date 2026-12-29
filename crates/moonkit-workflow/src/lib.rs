//! Workflows: steps, the links between them, and where a run of one stands.
//!
//! A [`Workflow`] is data that was checked: an agent writes it, an app draws
//! it, a person changes it. A [`Run`] says what to do next. It does nothing
//! itself: no clock, thread, async runtime, database or UI. An app calls
//! [`Run::claim`], saves the one step that changed, does the work it names,
//! and calls [`Run::finish`].
//!
//! What a step can do is the app's own type, an [`Action`]. The [`actions`]
//! most apps want are here to put in it.
//!
//! # Features
//!
//! None is on by default.
//!
//! - `luau` adds `luau::run`, which runs a code step in a sandbox. It builds
//!   Luau, which needs a C++ compiler.
//!
//! # Example
//!
//! ```
//! use {
//!     moonkit_workflow::{
//!         Action, Claim, Effect, Finish, Outcome, Run, Template, UnixMillis, Workflow,
//!         actions::{Ask, Notify},
//!     },
//!     serde::{Deserialize, Serialize},
//!     serde_json::json,
//! };
//!
//! #[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
//! #[serde(rename_all = "kebab-case", tag = "kind")]
//! enum Act {
//!     Agent(Ask),
//!     Notify(Notify),
//! }
//!
//! impl Action for Act {
//!     fn templates(&self) -> Vec<&Template> {
//!         match self {
//!             Self::Agent(ask) => ask.templates(),
//!             Self::Notify(notify) => notify.templates(),
//!         }
//!     }
//!
//!     fn effect(&self) -> Effect {
//!         match self {
//!             Self::Agent(ask) => ask.effect(),
//!             Self::Notify(notify) => notify.effect(),
//!         }
//!     }
//! }
//!
//! let workflow: Workflow<Act> = serde_json::from_value(json!({
//!     "title": "Morning",
//!     "steps": [
//!         { "id": "sum", "title": "Summarize",
//!           "do": { "kind": "agent", "prompt": "Summarize: {{input.news}}" } },
//!         { "id": "tell", "title": "Tell me",
//!           "do": { "kind": "notify", "text": "{{sum.text}}" } },
//!     ],
//!     "links": [{ "from": "sum", "to": "tell" }],
//! }))?;
//!
//! let mut run = Run::new(workflow, json!({ "news": "Rain" }));
//! let mut now = 0;
//! let outcome = loop {
//!     now += 1;
//!     let (step, answer) = match run.claim(UnixMillis(now)) {
//!         // Saved, and nothing to do.
//!         Claim::Settled(_) => continue,
//!         Claim::Ended(outcome) => break outcome,
//!         Claim::Waiting | Claim::Unknown(_) => panic!("each step is finished below"),
//!         // An app saves the run here, then does the work.
//!         Claim::Act { step, action: Act::Agent(_) } => (step.clone(), json!({ "text": "Wet" })),
//!         Claim::Act { step, action: Act::Notify(_) } => (step.clone(), json!(null)),
//!     };
//!     run.finish(&step, Finish::Done(answer), UnixMillis(now))?;
//! };
//! assert_eq!(outcome, Outcome::Done);
//! # Ok::<(), Box<dyn std::error::Error>>(())
//! ```

pub mod actions;
mod check;
mod condition;
mod error;
mod id;
#[cfg(feature = "luau")]
pub mod luau;
mod run;
mod saved;
mod template;
mod workflow;

pub use {
    condition::{Branch, Condition, Test},
    error::{Error, Problem, Problems, Result, ValueError},
    id::StepId,
    moonkit_time::UnixMillis,
    run::{Claim, Finish, Outcome, Run, StepState},
    template::{Reference, Results, Template},
    workflow::{Action, Change, Draft, Effect, Link, MAX_LINKS, MAX_STEPS, Step, Work, Workflow},
};
