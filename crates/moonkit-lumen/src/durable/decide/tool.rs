//! Tool calls and what they may have changed.

use {
    super::{Active, Result, changes, write},
    crate::durable::{
        Addition, Changes, Decision, Draining, Effect, EffectEvidence, EffectId, EffectState,
        EffectStatus, Evidence, Finding, Found, Intent, Kept, Phase, Rejection, Replay, Reply,
        Response, Resume, Run, RunId, Task, TaskId, TaskState, ToolOutcome, ToolResult, View,
    },
    moonkit_time::UnixMillis,
};

fn task<'a>(response: &'a mut Response, id: &TaskId) -> Result<&'a mut Task> {
    let found = response.tasks.iter_mut().find(|task| task.id == *id);
    found.ok_or_else(|| Rejection::UnknownTask { task: id.clone() })
}

/// The batch of a run that is not over, parked and stopped ones included.
pub(super) fn batch(run: &mut Run) -> Option<&mut Response> {
    match &mut run.phase {
        Phase::Responded(response)
        | Phase::Parked {
            resume: Resume::Responded(response),
            ..
        }
        | Phase::Cancelling {
            work: Draining::Batch(response),
            ..
        } => Some(response),
        Phase::Ready
        | Phase::Requesting(_)
        | Phase::Parked {
            resume: Resume::Ready,
            ..
        }
        | Phase::Cancelling {
            work: Draining::Nothing | Draining::Request(_),
            ..
        }
        | Phase::Finished { .. } => None,
    }
}

/// A batch with calls ends only with something for the log. What is kept about
/// the calls goes in the same commit, and the log has only what led to them,
/// so the next run would never know that they ran.
pub(super) fn ensure_told(active: &mut Active, added: Option<&Addition>) -> Result<()> {
    if added.is_some_and(|added| !added.entries.is_empty()) {
        return Ok(());
    }
    let tasks = batch(&mut active.run).map(|batch| batch.tasks());
    let tasks = tasks.unwrap_or_default().iter();
    let tasks = tasks.map(|task| task.id.clone()).collect::<Vec<_>>();
    if tasks.is_empty() {
        return Ok(());
    }
    Err(Rejection::HistoryMissing { tasks })
}

pub(super) fn intend(
    mut active: Active,
    id: &TaskId,
    intent: Intent,
    at: UnixMillis,
) -> Result<Decision> {
    if !matches!(active.run.phase, Phase::Responded(_)) {
        return Err(active.wrong_phase());
    }
    if active.effects.iter().any(|e| e.id == intent.effect) {
        let effect = intent.effect;
        return Err(Rejection::EffectExists { effect });
    }
    let writer = active.writer();
    let barrier = active.ensure_no_barrier();
    let Some(response) = batch(&mut active.run) else {
        return Err(Rejection::RecordsDisagree);
    };
    let task = task(response, id)?;
    let replaced = match &task.state {
        TaskState::Pending | TaskState::NotRun => None,
        TaskState::Ran => {
            let task = id.clone();
            return Err(Rejection::TaskRan { task });
        },
        TaskState::Open { effect, .. } => {
            let Some(open) = active.effects.iter().find(|e| e.id == *effect) else {
                return Err(Rejection::RecordsDisagree);
            };
            let effect = effect.clone();
            if open.in_flight(writer) {
                return Err(Rejection::EffectInFlight { effect });
            }
            // The policy it was dispatched under and today's must both allow
            // a second run.
            if !open.is_interrupted_read(writer) || intent.replay != Replay::Allowed {
                return Err(Rejection::EffectUncertain { effect });
            }
            let status = EffectStatus::Retired { at };
            Some(Effect {
                status,
                ..open.clone()
            })
        },
    };
    barrier?;
    task.state = TaskState::Open {
        effect: intent.effect.clone(),
    };
    let evidence = EffectEvidence {
        effect: intent.effect.clone(),
        payload: intent.evidence,
    };
    let effect = Effect {
        id: intent.effect,
        conversation: active.run.conversation.clone(),
        run: active.run.id.clone(),
        task: id.clone(),
        action: intent.action,
        replay: intent.replay,
        status: EffectStatus::InFlight { writer },
    };
    Ok(write(Reply::Done, Changes {
        effects: replaced.into_iter().chain([effect]).collect(),
        evidence: Some(evidence),
        ..active.save()
    }))
}

/// Takes an outcome from the writer that dispatched the call, once. Anything
/// later is a claim about an uncertain effect and goes through [`resolve`].
pub(super) fn record(
    mut active: Active,
    id: &EffectId,
    outcome: ToolOutcome,
    at: UnixMillis,
) -> Result<Decision> {
    let effect = own_effect(&active.effects, &active.run.id, id)?.clone();
    if !effect.in_flight(active.writer()) {
        let effect = id.clone();
        return Err(Rejection::EffectUncertain { effect });
    }
    let ToolOutcome {
        result,
        effect: state,
    } = outcome;
    let host = Evidence::Host;
    let (state, status) = match state {
        // Running it again would change nothing, so neither does not knowing.
        EffectState::Uncertain if effect.replay == Replay::Allowed => {
            (TaskState::Ran, EffectStatus::Retired { at })
        },
        EffectState::NotDispatched => (TaskState::NotRun, settled(Found::NotDone, host, at)),
        EffectState::Completed => (TaskState::Ran, settled(Found::Done, host, at)),
        EffectState::Uncertain => (
            TaskState::Open { effect: id.clone() },
            EffectStatus::Uncertain { since: at },
        ),
    };
    set_task(&mut active.run, &effect, state)?;
    let kept = Kept::result(effect.run.clone(), effect.task.clone(), result);
    Ok(write(Reply::Done, Changes {
        kept: vec![kept],
        effects: vec![Effect { status, ..effect }],
        ..active.save()
    }))
}

/// Takes a read back to before it was dispatched. What it was is kept like
/// that of an action that did not happen.
pub(super) fn drop_read(
    view: View,
    run: &RunId,
    id: &EffectId,
    at: UnixMillis,
) -> Result<Decision> {
    let evidence = view.evidence.clone();
    let mut active = Active::new(view, run)?;
    if !matches!(active.run.phase, Phase::Responded(_)) {
        return Err(active.wrong_phase());
    }
    let effect = own_effect(&active.effects, run, id)?.clone();
    if !effect.in_flight(active.writer()) || effect.replay != Replay::Allowed {
        let effect = id.clone();
        return Err(Rejection::EffectUncertain { effect });
    }
    set_task(&mut active.run, &effect, TaskState::Pending)?;
    let kept = evidence.map(|intent| Kept::intent(run.clone(), effect.task.clone(), intent));
    let status = EffectStatus::Retired { at };
    Ok(write(Reply::Done, Changes {
        kept: kept.into_iter().collect(),
        effects: vec![Effect { status, ..effect }],
        ..active.save()
    }))
}

pub(super) fn refuse(mut active: Active, id: &TaskId, result: ToolResult) -> Result<Decision> {
    if !matches!(active.run.phase, Phase::Responded(_)) {
        return Err(active.wrong_phase());
    }
    let writer = active.writer();
    let Some(response) = batch(&mut active.run) else {
        return Err(Rejection::RecordsDisagree);
    };
    let task = task(response, id)?;
    // A reset can leave the effect without its intent.
    if let Some(open) = task
        .open_effect(&active.effects)
        .filter(|e| !e.in_flight(writer))
    {
        let effect = open.id.clone();
        return Err(Rejection::EffectUncertain { effect });
    }
    match &task.state {
        TaskState::Pending | TaskState::NotRun => task.state = TaskState::NotRun,
        TaskState::Ran => {
            let task = id.clone();
            return Err(Rejection::TaskRan { task });
        },
        TaskState::Open { effect, .. } => {
            let effect = effect.clone();
            let running = active
                .effects
                .iter()
                .any(|e| e.id == effect && e.in_flight(writer));
            return Err(match running {
                true => Rejection::EffectInFlight { effect },
                false => Rejection::EffectUncertain { effect },
            });
        },
    }
    let kept = Kept::result(active.run.id.clone(), id.clone(), result);
    Ok(write(Reply::Done, Changes {
        kept: vec![kept],
        ..active.save()
    }))
}

/// Settles one effect that may have run. Its run may be over, or lost to a
/// reset, in which case only the effect changes.
pub(super) fn resolve(
    view: View,
    run: &RunId,
    id: &EffectId,
    finding: Finding,
    by: Evidence,
    at: UnixMillis,
) -> Result<Decision> {
    let effect = own_effect(&view.effects, run, id)?.clone();
    if effect.in_flight(view.session.generation) {
        let effect = id.clone();
        return Err(Rejection::EffectInFlight { effect });
    }
    let (run, task) = (effect.run.clone(), effect.task.clone());
    let (found, state, kept) = match finding {
        Finding::Done { result } => {
            let kept = Kept::result(run, task, result);
            (Found::Done, TaskState::Ran, Some(kept))
        },
        Finding::NotDone => {
            let kept = view.evidence.map(|intent| Kept::intent(run, task, intent));
            (Found::NotDone, TaskState::Pending, kept)
        },
    };
    let run = view
        .run
        .and_then(|mut run| found_out(&mut run, &effect, state).then_some(run));
    // Nobody waits for it any more if its run does not change.
    let kept = kept.filter(|_| run.is_some());
    let status = settled(found, by, at);
    Ok(write(Reply::Done, Changes {
        run,
        kept: kept.into_iter().collect(),
        effects: vec![Effect { status, ..effect }],
        ..changes(view.session)
    }))
}

fn settled(found: Found, by: Evidence, at: UnixMillis) -> EffectStatus {
    EffectStatus::Settled { found, by, at }
}

fn own_effect<'a>(effects: &'a [Effect], run: &RunId, id: &EffectId) -> Result<&'a Effect> {
    let found = effects.iter().find(|e| e.id == *id && e.run == *run);
    found.ok_or_else(|| Rejection::UnknownEffect { effect: id.clone() })
}

/// Gives the call that dispatched `effect` its outcome, stopped or not.
fn set_task(run: &mut Run, effect: &Effect, state: TaskState) -> Result<()> {
    let response = batch(run).ok_or(Rejection::RecordsDisagree)?;
    let task = task(response, &effect.task)?;
    if !waits_on(&task.state, effect) {
        return Err(Rejection::RecordsDisagree);
    }
    task.state = state;
    Ok(())
}

fn waits_on(state: &TaskState, effect: &Effect) -> bool {
    match state {
        TaskState::Open { effect: open, .. } => *open == effect.id,
        TaskState::Pending | TaskState::NotRun | TaskState::Ran => false,
    }
}

/// Applies what was found out, if a call can still use it, and says whether
/// it did. A reset can take the run back to before the intent, or before the
/// call itself. The call must then not run again if it was done.
fn found_out(run: &mut Run, effect: &Effect, state: TaskState) -> bool {
    let done = matches!(state, TaskState::Ran);
    let Some(response) = batch(run) else {
        return false;
    };
    let Ok(task) = task(response, &effect.task) else {
        return false;
    };
    let usable = match &task.state {
        TaskState::Open { .. } => waits_on(&task.state, effect),
        TaskState::Pending | TaskState::NotRun => done,
        TaskState::Ran => false,
    };
    if usable {
        task.state = state;
    }
    usable
}
