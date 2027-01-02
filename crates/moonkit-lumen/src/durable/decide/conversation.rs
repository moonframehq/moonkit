//! Conversations, retained answers and the review hold.

use {
    super::{Result, changes, unchanged, write},
    crate::durable::{
        Answer, Changes, Conversation, ConversationId, ConversationState, Decision, Head,
        HoldReason, Outcome, ReceiptState, Rejection, Reply, Session, SessionStatus, View,
    },
    moonkit_time::UnixMillis,
};

pub(super) fn create(view: View, id: ConversationId) -> Result<Decision> {
    if let Some(existing) = view.conversation {
        return Err(match existing.state {
            ConversationState::Live { .. } => Rejection::ConversationExists,
            ConversationState::Deleted => Rejection::ConversationDeleted,
        });
    }
    let state = ConversationState::Live {
        head: Head::default(),
        active: None,
        log: None,
    };
    let conversation = Some(Conversation { id, state });
    Ok(write(Reply::Done, Changes {
        conversation,
        ..changes(view.session)
    }))
}

pub(super) fn delete(view: View, id: ConversationId) -> Result<Decision> {
    let existing = view.conversation.ok_or(Rejection::UnknownConversation)?;
    match existing.state {
        ConversationState::Deleted => return Ok(unchanged(Reply::Done)),
        ConversationState::Live {
            active: Some(active),
            ..
        } => return Err(Rejection::ConversationBusy { active }),
        ConversationState::Live { active: None, .. } => {},
    }
    let state = ConversationState::Deleted;
    Ok(write(Reply::Done, Changes {
        purge: Some(id.clone()),
        conversation: Some(Conversation { id, state }),
        ..changes(view.session)
    }))
}

pub(super) fn delete_answer(view: View) -> Result<Decision> {
    let mut receipt = view.receipt.ok_or(Rejection::UnknownSubmission)?;
    match receipt.state {
        ReceiptState::Settled(Outcome::Completed(Answer::Kept { .. })) => {},
        ReceiptState::Active
        | ReceiptState::Settled(
            Outcome::Completed(Answer::Expired) | Outcome::Failed(_) | Outcome::Cancelled,
        ) => return Ok(unchanged(Reply::Done)),
    }
    receipt.state = ReceiptState::Settled(Outcome::Completed(Answer::Expired));
    Ok(write(Reply::Done, Changes {
        receipt: Some(receipt),
        ..changes(view.session)
    }))
}

/// A second reason does not replace the first, which the person has not
/// answered yet.
pub(super) fn hold(session: &mut Session, reason: HoldReason, since: UnixMillis) {
    match session.status {
        SessionStatus::Held { .. } => {},
        SessionStatus::Open => session.status = SessionStatus::Held { reason, since },
    }
}

pub(super) fn hold_session(mut view: View, reason: HoldReason, since: UnixMillis) -> Decision {
    let before = view.session.status;
    hold(&mut view.session, reason, since);
    if view.session.status == before {
        return unchanged(Reply::Done);
    }
    write(Reply::Done, changes(view.session))
}

pub(super) fn release(mut view: View) -> Decision {
    match view.session.status {
        SessionStatus::Open => unchanged(Reply::Done),
        SessionStatus::Held { .. } => {
            view.session.status = SessionStatus::Open;
            write(Reply::Done, changes(view.session))
        },
    }
}
