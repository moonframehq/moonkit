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

/// For one result, whether following a link from this step guarantees
/// the result somewhere in the run. An action follows both sets of links.
#[derive(Clone, Copy, Default)]
struct Reaches {
    yes: bool,
    no: bool,
}

impl Reaches {
    fn on(self, when: Option<Branch>) -> bool {
        match when {
            Some(Branch::Yes) => self.yes,
            Some(Branch::No) => self.no,
            None => self.yes && self.no,
        }
    }
}

type Neighbors = Vec<(usize, Option<Branch>)>;

/// Two passes per result, each visiting each link once. A guarantee alone
/// is not enough: the consumer must also wait for the result's step.
fn available(
    result: usize,
    order: &[usize],
    incoming: &[Neighbors],
    outgoing: &[Neighbors],
) -> Vec<bool> {
    let mut reaches = vec![Reaches::default(); order.len()];
    let mut always = false;
    for &at in order.iter().rev() {
        let mut here = Reaches {
            yes: at == result,
            no: at == result,
        };
        for &(to, when) in &outgoing[at] {
            if reaches[to].on(None) {
                here.yes |= when != Some(Branch::No);
                here.no |= when != Some(Branch::Yes);
            }
        }
        // Every root runs, including those on independent paths.
        always |= incoming[at].is_empty() && here.on(None);
        reaches[at] = here;
    }

    let mut guaranteed = vec![always; order.len()];
    let mut before = vec![false; order.len()];
    for &at in order {
        let links = &incoming[at];
        // Any one link can start the step. All such ways in must imply
        // the result, including through siblings following the same answer.
        guaranteed[at] |= !links.is_empty()
            && links
                .iter()
                .all(|&(from, when)| guaranteed[from] || reaches[from].on(when));
        before[at] = links
            .iter()
            .any(|&(from, _)| from == result || before[from]);
    }
    for &at in order {
        before[at] &= guaranteed[at];
    }
    before
}

/// Every reference to a step that is not sure to have run before.
pub fn references<A: Action>(draft: &Draft<A>, order: &[usize]) -> Vec<Problem> {
    let places = draft
        .steps
        .iter()
        .enumerate()
        .map(|(index, step)| (&step.id, index))
        .collect::<BTreeMap<_, _>>();
    let mut incoming = vec![Neighbors::new(); order.len()];
    let mut outgoing = vec![Neighbors::new(); order.len()];
    for link in &draft.links {
        let (from, to) = (places[&link.from], places[&link.to]);
        incoming[to].push((from, link.when));
        outgoing[from].push((to, link.when));
    }
    let mut results = vec![None; order.len()];
    let mut problems = Vec::new();
    for &at in order {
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
            let ready = results[*place]
                .get_or_insert_with(|| available(*place, order, &incoming, &outgoing));
            if !ready[at] {
                problems.push(Problem::ReferenceToMaybe { step, reference });
            }
        }
    }
    problems
}
