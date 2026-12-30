use {
    crate::{Branch, Condition, Problem, Problems, Reference, StepId, Template, check},
    serde::{Deserialize, Serialize},
    std::collections::BTreeMap,
};

/// The most steps a workflow has.
pub const MAX_STEPS: usize = 200;
/// The most links a workflow has.
pub const MAX_LINKS: usize = 1000;

/// What a step can do: the app's own type, often an enum of [`crate::actions`]
/// and a few of its own. It is saved with the workflow.
pub trait Action {
    /// Every text in it that may hold references, so the workflow can check
    /// them. One left out is found only when the step runs.
    fn templates(&self) -> Vec<&Template>;

    /// Whether doing it twice does harm.
    fn effect(&self) -> Effect;
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Effect {
    /// Changes nothing outside the run, so it can be done again.
    Reads,
    /// Sends, writes or spends. When the app stops in the middle of it, only
    /// a person can say whether it happened.
    Acts,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Step<A> {
    pub id: StepId,
    pub title: String,
    #[serde(flatten)]
    pub work: Work<A>,
}

// A flattened enum consumes only the first matching key. Read both fields
// explicitly so order cannot decide whether the step asks or acts.
impl<'de, A: Deserialize<'de>> Deserialize<'de> for Step<A> {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        #[derive(Deserialize)]
        #[serde(deny_unknown_fields, bound(deserialize = "A: Deserialize<'de>"))]
        struct Fields<A> {
            id: StepId,
            title: String,
            #[serde(rename = "if", default, deserialize_with = "present")]
            question: Option<Condition>,
            #[serde(rename = "do", default, deserialize_with = "present")]
            action: Option<A>,
        }

        // An explicit null is a supplied field, even for nullable app actions.
        fn present<'de, T: Deserialize<'de>, D: serde::Deserializer<'de>>(
            d: D,
        ) -> Result<Option<T>, D::Error> {
            T::deserialize(d).map(Some)
        }

        let Fields {
            id,
            title,
            question,
            action,
        } = Fields::deserialize(deserializer)?;
        let work = match (question, action) {
            (Some(question), None) => Work::Ask(question),
            (None, Some(action)) => Work::Act(action),
            _ => {
                return Err(serde::de::Error::custom(
                    "a step needs exactly one of 'if' and 'do'",
                ));
            },
        };
        Ok(Self { id, title, work })
    }
}

/// In JSON, `"if": { ... }` or `"do": { ... }`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Work<A> {
    #[serde(rename = "if")]
    Ask(Condition),
    #[serde(rename = "do")]
    Act(A),
}

impl<A: Action> Step<A> {
    pub(crate) fn references(&self) -> Vec<&Reference> {
        match &self.work {
            Work::Ask(condition) => vec![&condition.value],
            Work::Act(action) => {
                let templates = action.templates().into_iter();
                templates.flat_map(Template::references).collect()
            },
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Link {
    pub from: StepId,
    pub to: StepId,
    /// Which answer it follows, for a link from a question and no other.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub when: Option<Branch>,
}

/// A workflow nobody checked yet, to build or edit.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Draft<A> {
    pub title: String,
    pub steps: Vec<Step<A>>,
    #[serde(default = "Vec::new")]
    pub links: Vec<Link>,
}

/// A workflow that can run: its links go one way, and a step only uses results
/// that are there whenever it runs.
///
/// A step runs once every step before it is done or left out, if at least one
/// link to it was followed. So two branches can meet again in one step.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(
    bound(
        deserialize = "A: Action + Deserialize<'de>",
        serialize = "A: Clone + Serialize"
    ),
    into = "Draft<A>",
    try_from = "Draft<A>"
)]
pub struct Workflow<A> {
    draft: Draft<A>,
    /// Places in `draft.steps`, each step after all those before it.
    order: Vec<usize>,
}

/// How a step differs from the one with its id in an earlier version.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Change {
    Added,
    Changed,
    Removed,
}

impl<A> Workflow<A> {
    #[must_use]
    pub fn title(&self) -> &str {
        &self.draft.title
    }

    /// In the order they were written.
    #[must_use]
    pub fn steps(&self) -> &[Step<A>] {
        &self.draft.steps
    }

    #[must_use]
    pub fn links(&self) -> &[Link] {
        &self.draft.links
    }

    #[must_use]
    pub fn step(&self, id: &StepId) -> Option<&Step<A>> {
        self.draft.steps.iter().find(|step| step.id == *id)
    }

    /// To edit: check the result again with [`Workflow::try_from`].
    #[must_use]
    pub fn into_draft(self) -> Draft<A> {
        self.draft
    }

    /// Each step after all those before it.
    pub(crate) fn ordered(&self) -> impl Iterator<Item = &Step<A>> {
        self.order.iter().map(|index| &self.draft.steps[*index])
    }

    pub(crate) fn links_to<'a>(&'a self, id: &'a StepId) -> impl Iterator<Item = &'a Link> {
        self.draft.links.iter().filter(move |link| link.to == *id)
    }
}

impl<A: PartialEq> Workflow<A> {
    /// What to mark in a drawing after an edit. A step whose links alone
    /// changed is not in it.
    #[must_use]
    pub fn changes_since(&self, earlier: &Self) -> BTreeMap<StepId, Change> {
        let removed = earlier
            .steps()
            .iter()
            .filter(|step| self.step(&step.id).is_none())
            .map(|step| (step.id.clone(), Change::Removed));
        let mut changes = removed.collect::<BTreeMap<_, _>>();
        for step in self.steps() {
            let change = match earlier.step(&step.id) {
                None => Change::Added,
                Some(before) if before != step => Change::Changed,
                Some(_) => continue,
            };
            changes.insert(step.id.clone(), change);
        }
        changes
    }
}

impl<A: Action> TryFrom<Draft<A>> for Workflow<A> {
    type Error = Problems;

    fn try_from(draft: Draft<A>) -> Result<Self, Problems> {
        let order = check::order(&draft)?;
        let problems: Vec<Problem> = check::references(&draft, &order);
        if !problems.is_empty() {
            return Err(Problems(problems));
        }
        Ok(Self { draft, order })
    }
}

impl<A> From<Workflow<A>> for Draft<A> {
    fn from(workflow: Workflow<A>) -> Self {
        workflow.draft
    }
}
