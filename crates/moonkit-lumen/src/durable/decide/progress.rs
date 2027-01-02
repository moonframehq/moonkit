//! Moving a run from one step to the next, and waiting between them.

use {
    super::{Active, Result, tool::ensure_told, unchanged, write},
    crate::durable::{
        Addition, Changes, Checkpoint, CheckpointHeader, Decision, Draining, Head, Payload, Phase,
        Rejection, Reply, Resume, Wait, WakeCause,
    },
    moonkit_time::UnixMillis,
};

pub(super) fn advance(
    mut active: Active,
    expected: Head,
    state: Option<Payload>,
    added: Option<Addition>,
) -> Result<Decision> {
    ensure_settled(&active)?;
    active.ensure_head(expected)?;
    active.ensure_no_barrier()?;
    ensure_told(&mut active, added.as_ref())?;
    let entries = active.append(added)?;
    let forget = active.forget();
    active.run.phase = Phase::Ready;
    let checkpoint = state.map(|state| checkpoint(&mut active, state));
    let id = active.run.id.clone();
    Ok(write(Reply::Advanced(active.head), Changes {
        forget,
        checkpoint,
        entries,
        ..active.save_at(Some(id))
    }))
}

/// The run has a response and every one of its calls has a certain outcome.
pub(super) fn ensure_settled(active: &Active) -> Result<()> {
    match &active.run.phase {
        Phase::Responded(response) if response.is_settled() => Ok(()),
        Phase::Responded(_) => Err(Rejection::TasksUnsettled),
        Phase::Ready
        | Phase::Requesting(_)
        | Phase::Parked { .. }
        | Phase::Cancelling { .. }
        | Phase::Finished { .. } => Err(active.wrong_phase()),
    }
}

pub(super) fn park(
    mut active: Active,
    expected: Head,
    wait: Wait,
    state: Payload,
) -> Result<Decision> {
    let resume = match &active.run.phase {
        Phase::Ready => Resume::Ready,
        Phase::Responded(response) => Resume::Responded(response.clone()),
        Phase::Requesting(_)
        | Phase::Parked { .. }
        | Phase::Cancelling { .. }
        | Phase::Finished { .. } => return Err(active.wrong_phase()),
    };
    active.ensure_head(expected)?;
    // A parked run has no worker, so nothing may still be running for it.
    ensure_idle(&active)?;
    active.run.phase = Phase::Parked { wait, resume };
    Ok(write(Reply::Done, checkpointed(active, state)))
}

pub(super) fn wake(
    mut active: Active,
    expected: Head,
    cause: &WakeCause,
    state: Payload,
    now: UnixMillis,
) -> Result<Decision> {
    let Phase::Parked { wait, resume } = &active.run.phase else {
        return Err(active.wrong_phase());
    };
    let expired = wait.expires_at.filter(|at| *at <= now);
    match (cause, expired) {
        (WakeCause::Arrived(on), _) if *on != wait.on => return Err(Rejection::WrongCause),
        (WakeCause::Arrived(_), Some(at)) => return Err(Rejection::WaitExpired { at }),
        (WakeCause::Expired, None) => {
            let expires_at = wait.expires_at;
            return Err(Rejection::NotExpired { expires_at });
        },
        (WakeCause::Arrived(_), None) | (WakeCause::Expired, Some(_)) => {},
    }
    let phase = match resume {
        Resume::Ready => Phase::Ready,
        Resume::Responded(response) => Phase::Responded(response.clone()),
    };
    active.ensure_head(expected)?;
    active.run.phase = phase;
    Ok(write(Reply::Done, checkpointed(active, state)))
}

/// The runner's state at this point, which counts all time so far.
pub(super) fn checkpoint(active: &mut Active, state: Payload) -> Checkpoint {
    active.run.lost_ms = 0;
    let header = CheckpointHeader {
        run: active.run.id.clone(),
        head: active.run.head,
    };
    Checkpoint { header, state }
}

fn checkpointed(mut active: Active, state: Payload) -> Changes {
    Changes {
        checkpoint: Some(checkpoint(&mut active, state)),
        ..active.save()
    }
}

/// Nothing this writer started for the run is still running.
pub(super) fn ensure_idle(active: &Active) -> Result<()> {
    let writer = active.writer();
    let attempt = match &active.run.phase {
        Phase::Requesting(attempt) => Some(attempt),
        Phase::Cancelling {
            work: Draining::Request(attempt),
            ..
        } => Some(attempt),
        Phase::Cancelling {
            work: Draining::Nothing | Draining::Batch(_),
            ..
        }
        | Phase::Ready
        | Phase::Responded(_)
        | Phase::Parked { .. }
        | Phase::Finished { .. } => None,
    };
    if let Some(attempt) = attempt.filter(|attempt| attempt.in_flight(writer)) {
        let attempt = attempt.number;
        return Err(Rejection::AttemptInFlight { attempt });
    }
    let mut effects = active.effects.iter().filter(|e| e.run == active.run.id);
    if let Some(effect) = effects.find(|e| e.in_flight(writer)) {
        let effect = effect.id.clone();
        return Err(Rejection::EffectInFlight { effect });
    }
    Ok(())
}

/// Takes the person's choice for this reset. A later one asks again.
pub(super) fn confirm(mut active: Active) -> Result<Decision> {
    if matches!(active.run.phase, Phase::Cancelling { .. }) {
        return Err(active.wrong_phase());
    }
    let current = active.writer().reset();
    if active.run.confirmed_under == current {
        return Ok(unchanged(Reply::Done));
    }
    active.run.confirmed_under = current;
    Ok(write(Reply::Done, active.save()))
}
