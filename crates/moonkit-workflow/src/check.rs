//! What makes a draft a workflow.

use {
    crate::{Action, Branch, Draft, MAX_LINKS, MAX_STEPS, Problem, Problems, StepId, Work},
    std::collections::{BTreeMap, BTreeSet},
};

/// The steps, each after all those before it, once ids and links are right.
pub fn order<A>(draft: &Draft<A>) -> Result<Vec<usize>, Problems> {
    // Checked first and alone: the rest takes time that grows with them.
    if draft.steps.len() > MAX_STEPS {
        return Err(Problems(vec![Problem::TooManySteps]));
    }
    if draft.links.len() > MAX_LINKS {
        return Err(Problems(vec![Problem::TooManyLinks]));
    }
    if draft.steps.is_empty() {
        return Err(Problems(vec![Problem::NoSteps]));
    }
    let mut problems = Vec::new();
    let mut places = BTreeMap::new();
    for (index, step) in draft.steps.iter().enumerate() {
        if places.insert(&step.id, index).is_some() {
            problems.push(Problem::SameId(step.id.clone()));
        }
    }
    let mut seen = BTreeSet::new();
    for link in &draft.links {
        let (from, to) = (link.from.clone(), link.to.clone());
        let missing = [&link.from, &link.to]
            .into_iter()
            .find(|id| !places.contains_key(id));
        if let Some(missing) = missing.cloned() {
            problems.push(Problem::LinkToNothing { from, to, missing });
            continue;
        }
        // Yes and no may both lead to one step.
        if !seen.insert((&link.from, &link.to, link.when)) {
            problems.push(Problem::SameLink { from, to });
            continue;
        }
        match (&draft.steps[places[&link.from]].work, link.when) {
            (Work::Ask(_), None) => problems.push(Problem::NoBranch { from, to }),
            (Work::Act(_), Some(_)) => problems.push(Problem::NeedlessBranch { from, to }),
            (Work::Ask(_), Some(_)) | (Work::Act(_), None) => {},
        }
    }
    if !problems.is_empty() {
        return Err(Problems(problems));
    }
    sorted(draft, &places)
}

/// Takes a step once all those before it are taken, the first written first.
fn sorted<A>(draft: &Draft<A>, places: &BTreeMap<&StepId, usize>) -> Result<Vec<usize>, Problems> {
    let mut before = vec![0_usize; draft.steps.len()];
    for link in &draft.links {
        before[places[&link.to]] += 1;
    }
    let mut free = before
        .iter()
        .enumerate()
        .filter_map(|(index, count)| (*count == 0).then_some(index))
        .collect::<BTreeSet<_>>();
    let mut order = Vec::with_capacity(draft.steps.len());
    while let Some(index) = free.pop_first() {
        order.push(index);
        let id = &draft.steps[index].id;
        for link in draft.links.iter().filter(|link| link.from == *id) {
            let to = places[&link.to];
            before[to] -= 1;
            if before[to] == 0 {
                free.insert(to);
            }
        }
    }
    if order.len() == draft.steps.len() {
        return Ok(order);
    }
    // What is left is in a circle or after one. Going back from any of it
    // ends up in the circle.
    let left = |index: &usize| !order.contains(index);
    let mut at = (0..draft.steps.len()).find(left).unwrap_or_default();
    for _ in 0..draft.steps.len() {
        let id = &draft.steps[at].id;
        let back = draft.links.iter().filter(|link| link.to == *id);
        at = back.map(|link| places[&link.from]).find(left).unwrap_or(at);
    }
    Err(Problems(vec![Problem::Cycle(draft.steps[at].id.clone())]))
}

/// What is sure to have happened when a step runs.
#[derive(Clone, Default)]
struct Facts {
    ran: BTreeSet<usize>,
    /// Places in `draft.links` of those followed.
    followed: BTreeSet<usize>,
}

impl Facts {
    /// Adds what follows from them: a step a followed link leads to ran too,
    /// and so were all links from it that ask nothing.
    fn complete<A>(&mut self, draft: &Draft<A>, ends: &[(usize, usize)], order: &[usize]) {
        for &step in order {
            let answers = self.followed.iter().copied();
            let answers = answers.filter(|link| ends[*link].0 == step);
            let answer = answers.filter_map(|link| draft.links[link].when).next();
            let reached = self.followed.iter().any(|link| ends[*link].1 == step);
            if reached {
                self.ran.insert(step);
            }
            if !self.ran.contains(&step) {
                continue;
            }
            for (link, _) in ends.iter().enumerate().filter(|(_, end)| end.0 == step) {
                let when: Option<Branch> = draft.links[link].when;
                if when.is_none() || when == answer {
                    self.followed.insert(link);
                }
            }
        }
    }

    fn both(&self, other: &Self) -> Self {
        Self {
            ran: &self.ran & &other.ran,
            followed: &self.followed & &other.followed,
        }
    }
}

/// Every reference to a step that is not sure to have run before.
pub fn references<A: Action>(draft: &Draft<A>, order: &[usize]) -> Vec<Problem> {
    let places = draft
        .steps
        .iter()
        .enumerate()
        .map(|(index, step)| (&step.id, index))
        .collect::<BTreeMap<_, _>>();
    let ends = draft
        .links
        .iter()
        .map(|link| (places[&link.from], places[&link.to]))
        .collect::<Vec<_>>();
    let mut facts = vec![Facts::default(); draft.steps.len()];
    let mut before = vec![BTreeSet::new(); draft.steps.len()];
    let mut problems = Vec::new();
    for &at in order {
        // It runs if any link to it was followed: only what each of them
        // makes sure of is sure.
        let mut sure: Option<Facts> = None;
        for (link, &(from, _)) in ends.iter().enumerate().filter(|(_, end)| end.1 == at) {
            let mut one = facts[from].clone();
            one.ran.insert(from);
            one.followed.insert(link);
            one.complete(draft, &ends, order);
            sure = Some(sure.map_or_else(|| one.clone(), |sure| sure.both(&one)));
            let further = before[from].clone();
            before[at].extend(further);
            before[at].insert(from);
        }
        facts[at] = sure.unwrap_or_default();
        let step = &draft.steps[at];
        for reference in step.references() {
            let Some(id) = reference.step() else {
                continue;
            };
            let (id, reference) = (id, reference.clone());
            let step = step.id.clone();
            let Some(place) = places.get(id) else {
                problems.push(Problem::ReferenceToNothing { step, reference });
                continue;
            };
            if matches!(draft.steps[*place].work, Work::Ask(_)) {
                problems.push(Problem::ReferenceToQuestion { step, reference });
                continue;
            }
            if !before[at].contains(place) || !facts[at].ran.contains(place) {
                problems.push(Problem::ReferenceToMaybe { step, reference });
            }
        }
    }
    problems
}
