use {
    crate::{
        Action, Branch, Effect, Error, Link, Result, Results, StepId, UnixMillis, ValueError, Work,
        Workflow, saved::Saved,
    },
    serde::{Deserialize, Serialize},
    serde_json::Value,
    std::collections::{BTreeMap, BTreeSet},
};

/// Where a step of a run stands. In JSON, `{ "state": "done", ... }`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case", tag = "state")]
pub enum StepState {
    Waiting,
    Running {
        since: UnixMillis,
    },
    /// An action's result. In a run started with [`Run::again`], a time before
    /// that run began means the result was kept from the earlier one.
    Done {
        since: UnixMillis,
        until: UnixMillis,
        result: Value,
    },
    /// A question's answer.
    Answered {
        at: UnixMillis,
        branch: Branch,
    },
    /// A question failed while looking up or testing a value.
    QuestionFailed {
        at: UnixMillis,
        why: ValueError,
    },
    /// An app's failure message, also used by older saved questions.
    Failed {
        since: UnixMillis,
        until: UnixMillis,
        /// What to tell the person, and an agent asked to mend it.
        why: String,
    },
    /// No link to it was followed.
    Skipped,
    /// It may have acted and may not have. Only a person can say.
    Unknown {
        since: UnixMillis,
    },
}

/// How an action went.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Finish {
    Done(Value),
    /// It did nothing, or nothing that matters.
    Failed(String),
    /// It may have acted: a send that got no answer, say.
    Unknown,
}

/// What [`Run::claim`] asks of the app.
#[derive(Debug, PartialEq, Eq)]
pub enum Claim<'a, A> {
    /// This step is running now. Save it, then do the work, then
    /// [`Run::finish`] it. Claim again meanwhile for one that can run beside
    /// it, or wait to do one at a time.
    Act {
        step: &'a StepId,
        action: &'a A,
    },
    /// This step was answered, failed or skipped, with nothing to do. Save it
    /// and claim again.
    Settled(&'a StepId),
    /// Nothing until a running step is finished.
    Waiting,
    /// Nothing until a person says how this step ended: [`Run::resolve`].
    Unknown(&'a StepId),
    Ended(Outcome),
}

/// How a run ended.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Outcome {
    Done,
    Failed(StepId),
    Stopped,
}

/// One pass through a workflow, with the version of it that runs, so an edit
/// does not change a run under way.
///
/// It can be saved whole. [`Run::claim`], [`Run::finish`] and [`Run::resolve`]
/// each change one step at most, so an app can also save only that one, and
/// put the run together again with [`Run::restore`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(
    bound(
        deserialize = "A: Action + Deserialize<'de>",
        serialize = "A: Clone + Serialize"
    ),
    into = "Saved<A>",
    try_from = "Saved<A>"
)]
pub struct Run<A> {
    workflow: Workflow<A>,
    input: Value,
    /// One for each step of `workflow`.
    steps: BTreeMap<StepId, StepState>,
    stopped: Option<UnixMillis>,
}

enum Next {
    Start,
    Skip,
}

impl<A> Run<A> {
    /// `input` is what started it: a file's path, an event, or null.
    #[must_use]
    pub fn new(workflow: Workflow<A>, input: Value) -> Self {
        let steps = workflow.steps().iter();
        Self {
            steps: steps
                .map(|step| (step.id.clone(), StepState::Waiting))
                .collect(),
            workflow,
            input,
            stopped: None,
        }
    }

    #[must_use]
    pub fn workflow(&self) -> &Workflow<A> {
        &self.workflow
    }

    #[must_use]
    pub fn input(&self) -> &Value {
        &self.input
    }

    #[must_use]
    pub fn steps(&self) -> &BTreeMap<StepId, StepState> {
        &self.steps
    }

    /// When [`Self::stop`] was called.
    #[must_use]
    pub fn stopped(&self) -> Option<UnixMillis> {
        self.stopped
    }

    /// What the steps done so far gave.
    #[must_use]
    pub fn results(&self) -> Results {
        let mut results = Results::new(self.input.clone());
        for (id, state) in &self.steps {
            if let StepState::Done { result, .. } = state {
                results.insert(id, result.clone());
            }
        }
        results
    }

    /// Takes the next step, and changes that one at most. A failed step or
    /// [`Self::stop`] ends the run once what runs beside it is finished.
    pub fn claim(&mut self, now: UnixMillis) -> Claim<'_, A> {
        let failed = self.find(|state| {
            matches!(
                state,
                StepState::Failed { .. } | StepState::QuestionFailed { .. }
            )
        });
        let halted = match (self.stopped, failed) {
            (Some(_), _) => Some(Outcome::Stopped),
            (None, Some(step)) => Some(Outcome::Failed(step.clone())),
            (None, None) => None,
        };
        let running = self.find(|state| matches!(state, StepState::Running { .. }));
        if let Some(outcome) = halted {
            return match running {
                Some(_) => Claim::Waiting,
                None => Claim::Ended(outcome),
            };
        }
        let next = self
            .workflow
            .ordered()
            .find_map(|step| Some((step.id.clone(), self.next(&step.id)?)));
        let Some((id, next)) = next else {
            if running.is_some() {
                return Claim::Waiting;
            }
            let unknown = self.find(|state| matches!(state, StepState::Unknown { .. }));
            return unknown.map_or(Claim::Ended(Outcome::Done), Claim::Unknown);
        };
        // Its order lists its own steps, so it is there.
        let Some(step) = self.workflow.step(&id) else {
            return Claim::Waiting;
        };
        let (state, claim) = match (next, &step.work) {
            (Next::Skip, _) => (StepState::Skipped, Claim::Settled(&step.id)),
            (Next::Start, Work::Act(action)) => {
                let step = &step.id;
                (StepState::Running { since: now }, Claim::Act {
                    step,
                    action,
                })
            },
            (Next::Start, Work::Ask(condition)) => {
                let state = match condition.ask(&self.results()) {
                    Ok(branch) => StepState::Answered { at: now, branch },
                    Err(why) => StepState::QuestionFailed { at: now, why },
                };
                (state, Claim::Settled(&step.id))
            },
        };
        self.steps.insert(id, state);
        claim
    }

    /// Records how a running step went.
    pub fn finish(&mut self, step: &StepId, how: Finish, now: UnixMillis) -> Result<()> {
        let state = self.state_mut(step)?;
        let StepState::Running { since } = *state else {
            return Err(Error::NotRunning(step.clone()));
        };
        *state = how.state(since, now);
        Ok(())
    }

    /// Records what a person says of a step whose end is unknown. To do it
    /// again, use [`Self::again`] from it.
    pub fn resolve(&mut self, step: &StepId, how: Finish, now: UnixMillis) -> Result<()> {
        let state = self.state_mut(step)?;
        let StepState::Unknown { since } = *state else {
            return Err(Error::NotUnknown(step.clone()));
        };
        *state = how.state(since, now);
        Ok(())
    }

    /// Starts nothing more. What is running goes on until it is finished.
    pub fn stop(&mut self, now: UnixMillis) {
        self.stopped.get_or_insert(now);
    }

    fn state_mut(&mut self, step: &StepId) -> Result<&mut StepState> {
        self.steps
            .get_mut(step)
            .ok_or_else(|| Error::NoStep(step.clone()))
    }

    /// The first in the workflow's order, so the answer is always the same.
    fn find(&self, wanted: impl Fn(&StepState) -> bool) -> Option<&StepId> {
        let mut ids = self.workflow.ordered().map(|step| &step.id);
        ids.find(|id| self.steps.get(id).is_some_and(&wanted))
    }

    /// What to do with a waiting step, once all those before it are settled.
    fn next(&self, id: &StepId) -> Option<Next> {
        if !matches!(self.steps.get(id)?, StepState::Waiting) {
            return None;
        }
        self.incoming(id)
    }

    fn incoming(&self, id: &StepId) -> Option<Next> {
        let mut links = self.workflow.links_to(id).peekable();
        if links.peek().is_none() {
            return Some(Next::Start);
        }
        let followed = links
            .map(|link| self.followed(link))
            .collect::<Option<Vec<_>>>()?;
        if followed.contains(&true) {
            return Some(Next::Start);
        }
        Some(Next::Skip)
    }

    /// Whether a link was followed, once that is known.
    fn followed(&self, link: &Link) -> Option<bool> {
        match self.steps.get(&link.from)? {
            StepState::Done { .. } => Some(true),
            StepState::Answered { branch, .. } => Some(link.when == Some(*branch)),
            StepState::Skipped => Some(false),
            StepState::Waiting
            | StepState::Running { .. }
            | StepState::Failed { .. }
            | StepState::QuestionFailed { .. }
            | StepState::Unknown { .. } => None,
        }
    }
}

impl<A: Action> Run<A> {
    /// Restores a trusted snapshot. Checks prerequisites and recomputes
    /// answers, including when deserializing a whole run. The app must protect
    /// the workflow, inputs and action results against tampering.
    pub fn restore(
        workflow: Workflow<A>,
        input: Value,
        steps: BTreeMap<StepId, StepState>,
        stopped: Option<UnixMillis>,
    ) -> Result<Self> {
        let run = Self {
            workflow,
            input,
            steps,
            stopped,
        };
        if let Some(extra) = run.steps.keys().find(|id| run.workflow.step(id).is_none()) {
            return Err(Error::Saved(extra.clone()));
        }
        let mut results = None;
        for step in run.workflow.ordered() {
            let id = &step.id;
            let state = run.steps.get(id).ok_or_else(|| Error::Saved(id.clone()))?;
            let incoming = run.incoming(id);
            let started = matches!(incoming, Some(Next::Start));
            let mut answer = || match &step.work {
                Work::Act(_) => None,
                Work::Ask(question) => {
                    Some(question.ask(results.get_or_insert_with(|| run.results())))
                },
            };
            let fits = match state {
                StepState::Waiting => true,
                StepState::Skipped => matches!(incoming, Some(Next::Skip)),
                // Older runs stored question failures as ordinary failures.
                StepState::Failed { .. } => started,
                StepState::Running { .. } | StepState::Done { .. } | StepState::Unknown { .. } => {
                    started && matches!(step.work, Work::Act(_))
                },
                StepState::Answered { branch, .. } => started && answer() == Some(Ok(*branch)),
                StepState::QuestionFailed { why, .. } => {
                    started && matches!(answer(), Some(Err(ref cause)) if cause == why)
                },
            };
            if !fits {
                return Err(Error::Saved(id.clone()));
            }
        }
        Ok(run)
    }

    /// After the app stopped in the middle of a run, before claiming again:
    /// a step that was running waits again if it only [reads](Effect::Reads),
    /// and is unknown if it [acts](Effect::Acts), so nothing is sent twice.
    /// Answers with the steps it changed.
    pub fn recover(&mut self) -> Vec<StepId> {
        let mut changed = Vec::new();
        for step in self.workflow.steps() {
            let Some(state) = self.steps.get_mut(&step.id) else {
                continue;
            };
            let (StepState::Running { since }, Work::Act(action)) = (&*state, &step.work) else {
                continue;
            };
            *state = match action.effect() {
                Effect::Reads => StepState::Waiting,
                Effect::Acts => StepState::Unknown { since: *since },
            };
            changed.push(step.id.clone());
        }
        changed
    }
}

impl<A: PartialEq> Run<A> {
    /// A new run of `workflow`, which may be a later version, that does `from`
    /// and all after it again. It keeps the results before it, but for steps
    /// that changed, and those after them. A step whose end is unknown stays
    /// so, unless it is `from`. Finish or recover running actions first.
    /// Unless explicitly restarting from an unknown action, resolve it before
    /// changing or removing it, or rerunning any of its prerequisites.
    pub fn again(&self, workflow: Workflow<A>, from: &StepId) -> Result<Self> {
        if workflow.step(from).is_none() {
            return Err(Error::NoStep(from.clone()));
        }
        if let Some(id) = self.find(|state| matches!(state, StepState::Running { .. })) {
            return Err(Error::StillRunning(id.clone()));
        }
        for step in self.workflow.steps() {
            if step.id != *from
                && matches!(self.steps.get(&step.id), Some(StepState::Unknown { .. }))
                && workflow.step(&step.id).is_none()
            {
                return Err(Error::Unresolved(step.id.clone()));
            }
        }
        let mut run = Self::new(workflow, self.input.clone());
        let mut redone = BTreeSet::new();
        for step in run.workflow.ordered() {
            let state = self.steps.get(&step.id);
            let links = |workflow: &Workflow<A>| {
                let links = workflow.links_to(&step.id);
                links
                    .map(|link| (link.from.clone(), link.when))
                    .collect::<BTreeSet<_>>()
            };
            let same = self.workflow.step(&step.id) == Some(step)
                && links(&self.workflow) == links(&run.workflow);
            let after = run
                .workflow
                .links_to(&step.id)
                .any(|link| redone.contains(&link.from));
            let reusable = same && !after && step.id != *from;
            match state {
                // Resolving an old action must never open a newly denied branch.
                Some(StepState::Unknown { .. }) if !reusable && step.id != *from => {
                    return Err(Error::Unresolved(step.id.clone()));
                },
                Some(
                    kept @ (StepState::Unknown { .. }
                    | StepState::Done { .. }
                    | StepState::Answered { .. }
                    | StepState::Skipped),
                ) if reusable => {
                    run.steps.insert(step.id.clone(), kept.clone());
                },
                _ => {
                    redone.insert(step.id.clone());
                },
            }
        }
        Ok(run)
    }
}

impl Finish {
    fn state(self, since: UnixMillis, until: UnixMillis) -> StepState {
        match self {
            Self::Done(result) => StepState::Done {
                since,
                until,
                result,
            },
            Self::Failed(why) => StepState::Failed { since, until, why },
            Self::Unknown => StepState::Unknown { since },
        }
    }
}
