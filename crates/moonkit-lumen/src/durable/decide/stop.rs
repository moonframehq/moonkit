//! Stopping and finishing. Both go through the same writer, so whichever
//! commits first wins.

use {
    super::{
        Active, Result,
        conversation::hold,
        progress::{ensure_idle, ensure_settled},
        tool::ensure_told,
        unchanged, write,
    },
    crate::durable::{
        Answer, Changes, Decision, Draining, Effect, EffectStatus, Ending, Entry, Generation,
        HoldReason, Outcome, Phase, ReceiptState, Rejection, Reply, Resume, RunId, Stopped, View,
    },
    moonkit_time::UnixMillis,
};

pub(super) fn stop(view: View, id: &RunId, since: UnixMillis) -> Result<Decision> {
    let mut active = match Active::new(view, id) {
        Ok(active) => active,
        Err(Rejection::RunFinished { terminal }) => {
            return Ok(unchanged(Reply::Stop(Stopped::Finished(terminal))));
        },
        Err(rejection) => return Err(rejection),
    };
    let work = match active.run.phase {
        Phase::Cancelling { .. } => return Ok(unchanged(Reply::Stop(Stopped::Cancelling))),
        Phase::Requesting(attempt) => Draining::Request(attempt),
        Phase::Responded(response)
        | Phase::Parked {
            resume: Resume::Responded(response),
            ..
        } => Draining::Batch(response),
        Phase::Ready
        | Phase::Parked {
            resume: Resume::Ready,
            ..
        }
        | Phase::Finished { .. } => Draining::Nothing,
    };
    active.run.phase = Phase::Cancelling { since, work };
    Ok(write(Reply::Stop(Stopped::Cancelling), active.save()))
}

pub(super) fn finish(mut active: Active, ending: Ending, at: UnixMillis) -> Result<Decision> {
    let cancelling = matches!(active.run.phase, Phase::Cancelling { .. });
    let follows = active.run.head == active.head;
    let (outcome, added) = match ending {
        Ending::Completed {
            answer,
            until,
            added,
        } => {
            ensure_settled(&active)?;
            ensure_told(&mut active, added.as_ref())?;
            let outcome = Outcome::Completed(Answer::Kept { answer, until });
            (outcome, added)
        },
        Ending::Failed { .. } if cancelling => return Err(Rejection::Cancelling),
        Ending::Failed { failure, added } => (Outcome::Failed(failure), added),
        Ending::Cancelled { .. } if !cancelling => return Err(active.wrong_phase()),
        Ending::Cancelled { added } => (Outcome::Cancelled, added),
        Ending::Unreadable { failure } => {
            ensure_idle(&active)?;
            hold(&mut active.session, HoldReason::Records, at);
            let outcome = match cancelling {
                true => Outcome::Cancelled,
                false => Outcome::Failed(failure),
            };
            return Ok(settle(active, outcome, Vec::new(), at));
        },
    };
    ensure_idle(&active)?;
    // If something else moved the conversation, nothing of this run can follow
    // it, and refusing would keep the slot forever. The driver knows then that
    // it must show these calls instead.
    if follows {
        ensure_told(&mut active, added.as_ref())?;
    }
    let entries = active.append(added)?;
    Ok(settle(active, outcome, entries, at))
}

/// Ends the run, settles its receipt and frees the conversation together.
/// Effects that may have run stay open and keep blocking the session.
fn settle(mut active: Active, outcome: Outcome, entries: Vec<Entry>, at: UnixMillis) -> Decision {
    let forget = active.forget();
    let writer = active.writer();
    let terminal = outcome.terminal();
    active.run.phase = Phase::Finished { terminal, at };
    let own = active.effects.iter().filter(|e| e.run == active.run.id);
    let effects = own.filter_map(|e| left_behind(e, writer, at)).collect();
    let mut receipt = active.receipt.clone();
    receipt.state = ReceiptState::Settled(outcome);
    write(Reply::Done, Changes {
        forget,
        receipt: Some(receipt),
        entries,
        effects,
        ..active.save_at(None)
    })
}

/// An effect of a run that ends before it settled, if its record changes.
fn left_behind(effect: &Effect, writer: Generation, at: UnixMillis) -> Option<Effect> {
    let status = match effect.status {
        EffectStatus::InFlight { .. } if effect.is_interrupted_read(writer) => {
            EffectStatus::Retired { at }
        },
        EffectStatus::InFlight { .. } => EffectStatus::Uncertain { since: at },
        EffectStatus::Uncertain { .. }
        | EffectStatus::Settled { .. }
        | EffectStatus::Retired { .. } => return None,
    };
    Some(Effect {
        status,
        ..effect.clone()
    })
}
