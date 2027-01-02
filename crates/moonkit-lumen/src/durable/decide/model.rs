//! Model requests, which may be billed once sent.

use {
    super::{Active, Result, progress::checkpoint, write},
    crate::durable::{
        Addition, Attempt, AttemptFinding, AttemptOutcome, AttemptStatus, Budget, Changes,
        Decision, Destination, Draining, Head, Payload, Phase, Rejection, Reply, Responded,
    },
    moonkit_time::UnixMillis,
    std::collections::BTreeSet,
};

pub(super) fn begin(
    mut active: Active,
    head: Head,
    destination: Destination,
    budget: Budget,
    began: UnixMillis,
) -> Result<Decision> {
    match &active.run.phase {
        Phase::Ready => {},
        Phase::Requesting(attempt) => return Err(still_open(attempt, &active)),
        Phase::Responded(_)
        | Phase::Parked { .. }
        | Phase::Cancelling { .. }
        | Phase::Finished { .. } => return Err(active.wrong_phase()),
    }
    active.ensure_head(head)?;
    active.ensure_no_barrier()?;
    let number = active.run.attempts.saturating_add(1);
    active.run.attempts = number;
    active.run.phase = Phase::Requesting(Attempt {
        number,
        destination,
        budget,
        began,
        status: AttemptStatus::InFlight {
            writer: active.writer(),
        },
    });
    Ok(write(Reply::Attempt(number), active.save()))
}

fn still_open(attempt: &Attempt, active: &Active) -> Rejection {
    let number = attempt.number;
    if attempt.in_flight(active.writer()) {
        return Rejection::AttemptInFlight { attempt: number };
    }
    Rejection::AttemptUncertain { attempt: number }
}

/// The open request, if it is `number`.
fn open_attempt(active: &Active, number: u32) -> Result<&Attempt> {
    let attempt = match &active.run.phase {
        Phase::Requesting(attempt)
        | Phase::Cancelling {
            work: Draining::Request(attempt),
            ..
        } => attempt,
        Phase::Ready
        | Phase::Responded(_)
        | Phase::Parked { .. }
        | Phase::Cancelling {
            work: Draining::Nothing | Draining::Batch(_),
            ..
        }
        | Phase::Finished { .. } => return Err(Rejection::UnknownAttempt { attempt: number }),
    };
    if attempt.number != number {
        return Err(Rejection::UnknownAttempt { attempt: number });
    }
    Ok(attempt)
}

pub(super) fn record(
    active: Active,
    number: u32,
    outcome: AttemptOutcome,
    at: UnixMillis,
) -> Result<Decision> {
    let attempt = open_attempt(&active, number)?;
    if !attempt.in_flight(active.writer()) {
        return Err(Rejection::AttemptUncertain { attempt: number });
    }
    match outcome {
        AttemptOutcome::Responded(response) => responded(active, response),
        AttemptOutcome::NotAccepted { state } => retired(active, state),
        AttemptOutcome::Uncertain => {
            let uncertain = Attempt {
                status: AttemptStatus::Uncertain { since: at },
                ..attempt.clone()
            };
            Ok(uncertain_attempt(active, uncertain))
        },
    }
}

pub(super) fn resolve(
    mut active: Active,
    number: u32,
    finding: AttemptFinding,
) -> Result<Decision> {
    let attempt = open_attempt(&active, number)?;
    if attempt.in_flight(active.writer()) {
        return Err(Rejection::AttemptInFlight { attempt: number });
    }
    let lost = lost_ms(attempt);
    match finding {
        AttemptFinding::Retrieved(response) => responded(active, response),
        AttemptFinding::AskAgain => {
            active.run.lost_ms = active.run.lost_ms.saturating_add(lost);
            retired(active, None)
        },
    }
}

/// How long a worker waited for an answer that it then gave up on. Of one that
/// died nobody knows how long it did.
fn lost_ms(attempt: &Attempt) -> u64 {
    let AttemptStatus::Uncertain { since } = attempt.status else {
        return 0;
    };
    let waited = since.0.saturating_sub(attempt.began.0);
    u64::try_from(waited).unwrap_or_default()
}

/// Takes a response. The request is open only once, so its usage counts
/// once. After Stop, usage is all that is kept of it.
fn responded(mut active: Active, responded: Responded) -> Result<Decision> {
    let Responded {
        response,
        state,
        added,
    } = responded;
    if state.is_none() && !response.tasks().is_empty() {
        return Err(Rejection::StateMissing);
    }
    let mut seen = BTreeSet::new();
    for task in response.tasks() {
        if !seen.insert(&task.id) {
            let task = task.id.clone();
            return Err(Rejection::DuplicateTask { task });
        }
    }
    active.run.usage.saturating_add_assign(&response.usage);
    active.run.phase = match active.run.phase {
        Phase::Cancelling { since, .. } => Phase::Cancelling {
            since,
            work: Draining::Nothing,
        },
        Phase::Ready
        | Phase::Requesting(_)
        | Phase::Responded(_)
        | Phase::Parked { .. }
        | Phase::Finished { .. } => Phase::Responded(response),
    };
    keep(active, state, added)
}

/// Drops the open request, which leaves the run where it was before it.
fn retired(mut active: Active, state: Option<Payload>) -> Result<Decision> {
    active.run.phase = match active.run.phase {
        Phase::Cancelling { since, .. } => Phase::Cancelling {
            since,
            work: Draining::Nothing,
        },
        Phase::Ready
        | Phase::Requesting(_)
        | Phase::Responded(_)
        | Phase::Parked { .. }
        | Phase::Finished { .. } => Phase::Ready,
    };
    keep(active, state, None)
}

/// Saves the runner's state with the run and what it adds to the log, unless
/// Stop made both useless.
fn keep(mut active: Active, state: Option<Payload>, added: Option<Addition>) -> Result<Decision> {
    if matches!(active.run.phase, Phase::Cancelling { .. }) {
        return Ok(write(Reply::Done, active.save()));
    }
    let moved = added.is_some();
    let entries = active.append(added)?;
    let checkpoint = state.map(|state| checkpoint(&mut active, state));
    let id = active.run.id.clone();
    let saved = match moved {
        true => active.save_at(Some(id)),
        false => active.save(),
    };
    Ok(write(Reply::Done, Changes {
        checkpoint,
        entries,
        ..saved
    }))
}

fn uncertain_attempt(mut active: Active, attempt: Attempt) -> Decision {
    active.run.phase = match active.run.phase {
        Phase::Cancelling { since, .. } => Phase::Cancelling {
            since,
            work: Draining::Request(attempt),
        },
        Phase::Ready
        | Phase::Requesting(_)
        | Phase::Responded(_)
        | Phase::Parked { .. }
        | Phase::Finished { .. } => Phase::Requesting(attempt),
    };
    write(Reply::Done, active.save())
}
