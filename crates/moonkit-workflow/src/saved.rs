use {
    crate::{Action, Error, Run, StepId, StepState, UnixMillis, Workflow},
    serde::{Deserialize, Serialize},
    serde_json::Value,
    std::collections::BTreeMap,
};

/// A run as JSON, before it is known to fit its workflow.
#[derive(Serialize, Deserialize)]
#[serde(bound(
    deserialize = "A: Action + Deserialize<'de>",
    serialize = "A: Clone + Serialize"
))]
pub struct Saved<A> {
    workflow: Workflow<A>,
    #[serde(default)]
    input: Value,
    steps: BTreeMap<StepId, StepState>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    stopped: Option<UnixMillis>,
}

impl<A: Clone> From<Run<A>> for Saved<A> {
    fn from(run: Run<A>) -> Self {
        Self {
            workflow: run.workflow().clone(),
            input: run.input().clone(),
            steps: run.steps().clone(),
            stopped: run.stopped(),
        }
    }
}

impl<A: Action> TryFrom<Saved<A>> for Run<A> {
    type Error = Error;

    fn try_from(saved: Saved<A>) -> Result<Self, Error> {
        Self::restore(saved.workflow, saved.input, saved.steps, saved.stopped)
    }
}
