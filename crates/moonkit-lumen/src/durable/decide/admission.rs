//! Admitting a submission exactly once.

use {
    super::{Result, changes, ensure_open, unchanged, write},
    crate::durable::{
        Admission, Admit, Answer, Changes, Checkpoint, CheckpointHeader, Conversation,
        ConversationState, Decision, Outcome, Phase, Receipt, ReceiptState, Rejection, Reply, Run,
        Submission, View,
    },
    moonkit_llm::Usage,
    moonkit_time::UnixMillis,
};

/// The order of the checks is the contract. A receipt answers whatever else
/// is going on. Without one, an id from before a reset may have run and
/// been forgotten, and that stays true after the review. Only then does it
/// matter whether the session is held, the conversation is free and the
/// attachments are stored.
pub(super) fn admit(view: View, admit: Admit, now: UnixMillis) -> Result<Decision> {
    let Admit {
        submission,
        run,
        state,
    } = admit;
    if let Some(receipt) = view.receipt {
        return repeated(receipt, &submission, now).map(|a| unchanged(Reply::Admission(a)));
    }
    if submission.reset() != view.session.generation.reset() {
        return Err(Rejection::ReceiptUnknown);
    }
    ensure_open(&view.session)?;
    let conversation = view.conversation.ok_or(Rejection::UnknownConversation)?;
    let (head, log) = match conversation.state {
        ConversationState::Live {
            head,
            active: None,
            log,
        } => (head, log),
        ConversationState::Live {
            active: Some(active),
            ..
        } => return Err(Rejection::ConversationBusy { active }),
        ConversationState::Deleted => return Err(Rejection::ConversationDeleted),
    };
    if view.run.is_some() {
        return Err(Rejection::RunExists);
    }
    if !view.missing.is_empty() {
        let contents = view.missing;
        return Err(Rejection::ContentMissing { contents });
    }
    let id = conversation.id;
    Ok(write(
        Reply::Admission(Admission::Admitted { run: run.clone() }),
        Changes {
            conversation: Some(Conversation {
                id: id.clone(),
                state: ConversationState::Live {
                    head,
                    active: Some(run.clone()),
                    log,
                },
            }),
            receipt: Some(Receipt {
                conversation: id.clone(),
                submission: submission.id().clone(),
                fingerprint: submission.fingerprint(),
                run: run.clone(),
                state: ReceiptState::Active,
            }),
            run: Some(Run {
                id: run.clone(),
                conversation: id,
                submission: submission.id().clone(),
                confirmed_under: view.session.generation.reset(),
                head,
                attempts: 0,
                usage: Usage::default(),
                lost_ms: 0,
                phase: Phase::Ready,
            }),
            checkpoint: Some(Checkpoint {
                header: CheckpointHeader { run, head },
                state,
            }),
            submission: Some(submission),
            ..changes(view.session)
        },
    ))
}

fn repeated(receipt: Receipt, submission: &Submission, now: UnixMillis) -> Result<Admission> {
    let run = receipt.run;
    if receipt.fingerprint != submission.fingerprint() {
        return Err(Rejection::FingerprintMismatch { run });
    }
    let outcome = match receipt.state {
        ReceiptState::Active => return Ok(Admission::Running { run }),
        ReceiptState::Settled(outcome) => outcome.at(now),
    };
    Ok(match outcome {
        Outcome::Completed(Answer::Expired) => Admission::AnswerExpired { run },
        Outcome::Completed(Answer::Kept { .. }) | Outcome::Failed(_) | Outcome::Cancelled => {
            Admission::Settled { run, outcome }
        },
    })
}
