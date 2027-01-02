//! A storage boundary for one concrete model attempt. Save only complete
//! tool batches and successful answers to provider history. The interrupted
//! transcript suffix is kept separately by journal.rs for display only.

use std::{
    path::PathBuf,
    sync::{Arc, Mutex, OnceLock},
};

use {
    acp::v1 as wire,
    moonkit_harness::Error,
    moonkit_llm::{ChatMessage, ContentPart, UserContent},
};

use super::{
    Session, out,
    routing::Destination,
    session::{Append, State},
};

pub(super) const STORAGE: &str =
    "Could not save the completed step. Check the workspace before repeating any tool actions.";
pub(super) const INTERRUPTED: &str = "The previous turn stopped after using tools. Completed steps were saved. Check their results before repeating actions.";

const OMITTED: &str = "[Earlier image omitted for this text-only model]";

pub(super) enum HistoryImages {
    Included,
    Omitted(Arc<Vec<ChatMessage>>),
}

impl HistoryImages {
    // Only the current prompt can receive separate vision consent. Keep
    // historical image data out of both inference and summary requests.
    pub(super) fn omit(source: &Arc<Vec<ChatMessage>>) -> (Vec<ChatMessage>, Self) {
        let messages = source
            .iter()
            .map(|message| {
                let ChatMessage::User {
                    content: UserContent::Multimodal(parts),
                    name,
                } = message
                else {
                    return message.clone();
                };
                let parts = parts
                    .iter()
                    .map(|part| match part {
                        ContentPart::Image { .. } => ContentPart::Text(OMITTED.into()),
                        ContentPart::Text(_) => part.clone(),
                    })
                    .collect();
                ChatMessage::User {
                    content: UserContent::Multimodal(parts),
                    name: name.clone(),
                }
            })
            .collect();
        (messages, Self::Omitted(Arc::clone(source)))
    }

    // The harness appends to the original prefix and compacts only its
    // request copies. Restore just the image slots, never names or private
    // notes removed when making the history portable across destinations.
    fn restore(&self, history: &mut [ChatMessage]) -> Result<(), wire::Error> {
        let Self::Omitted(source) = self else {
            return Ok(());
        };
        for (index, message) in source.iter().enumerate() {
            let ChatMessage::User {
                content: UserContent::Multimodal(parts),
                ..
            } = message
            else {
                continue;
            };
            let Some(ChatMessage::User {
                content: UserContent::Multimodal(saved),
                ..
            }) = history.get_mut(index)
            else {
                return Err(out::failure(STORAGE));
            };
            if saved.len() != parts.len() {
                return Err(out::failure(STORAGE));
            }
            for (part, slot) in parts.iter().zip(saved) {
                if let ContentPart::Image { .. } = part {
                    if !matches!(slot, ContentPart::Text(text) if text == OMITTED) {
                        return Err(out::failure(STORAGE));
                    }
                    slot.clone_from(part);
                }
            }
        }
        Ok(())
    }
}

struct Pending {
    images: HistoryImages,
    path: PathBuf,
    durability: Arc<super::effects::Durability>,
    state: State,
}

enum Step<'a> {
    Tools,
    Answer(&'a mut State),
}

#[derive(Default)]
pub(super) struct Continuation {
    pending: Mutex<Option<Pending>>,
    appending: OnceLock<()>,
}

impl Continuation {
    pub(super) fn begin(
        &self,
        session: &mut Session,
        destination: Destination,
        choice: &str,
        scope: Option<String>,
        images: HistoryImages,
    ) {
        // Keep only the small header until the first complete checkpoint.
        // The previous turn remains intact if this attempt fails early.
        let mut state = session.state.header();
        state.history_origin = Some(destination);
        state.history_choice = Some(choice.into());
        state.history_scope = scope;
        *self
            .pending
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(Pending {
            images,
            path: session.path.clone(),
            durability: session.effects.durability.clone(),
            state,
        });
    }

    async fn save(
        &self,
        mut history: Vec<ChatMessage>,
        step: Step<'_>,
    ) -> Result<bool, wire::Error> {
        let (path, mut state, pipeline) = {
            let mut guard = self
                .pending
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let pending = guard.as_mut().ok_or_else(wire::Error::internal_error)?;
            pending.images.restore(&mut history)?;
            let mut state = pending.state.header();
            state.interrupted = matches!(step, Step::Tools);
            // A completed tool batch is a newer base than the last turn.
            // Only a plain follow-up can overlap the final directory sync
            // with delivery. Keep the first turn, tool checkpoints, their
            // final answers and interrupted recovery fully synchronous.
            let (prior, pipeline) = match step {
                Step::Answer(previous) if pending.state.history.is_empty() => {
                    let warm = previous.has_history() && !previous.interrupted;
                    (previous, warm)
                },
                Step::Tools | Step::Answer(_) => (&mut pending.state, false),
            };
            state.replace_history(history, prior);
            (pending.path.clone(), state, pipeline)
        };
        state.checkpoint = Some(uuid::Uuid::new_v4().to_string());
        // Keep serialization and file sync off the ACP runtime. If the turn
        // is cancelled, only the unpublished staging file can outlive it.
        let (file, state) =
            tokio::task::spawn_blocking(move || (Session::stage(&path, &mut state), state))
                .await
                .map_err(|_| wire::Error::internal_error())?;
        let mut guard = self
            .pending
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let pending = guard.as_mut().ok_or_else(wire::Error::internal_error)?;
        pending.state.publish(&pending.path, file?, state)?;
        if !pipeline {
            pending
                .durability
                .sync(&pending.path)
                .map_err(|_| out::failure(STORAGE))?;
        }
        Ok(pipeline)
    }

    pub(super) async fn checkpoint(
        &self,
        messages: &[ChatMessage],
    ) -> moonkit_harness::Result<(PathBuf, Option<String>)> {
        let fail = || Error::from(super::routing::Block::Storage);
        self.save(messages.to_vec(), Step::Tools)
            .await
            .map_err(|_| fail())?;
        let guard = self
            .pending
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let pending = guard.as_ref().ok_or_else(fail)?;
        Ok((pending.path.clone(), pending.state.checkpoint.clone()))
    }

    pub(super) fn appending(&self) -> bool {
        self.appending.get().is_some()
    }

    pub(super) async fn commit(
        &self,
        session: &mut Session,
        history: Vec<ChatMessage>,
    ) -> Result<(), wire::Error> {
        let plan = {
            let guard = self
                .pending
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let pending = guard.as_ref().ok_or_else(wire::Error::internal_error)?;
            session.state.append_plan(&pending.state)
        };
        let history = if let Some(plan) = plan {
            match plan
                .apply(session, history, &self.appending)
                .await
                .map_err(|_| out::failure(STORAGE))?
            {
                Append::Saved => {
                    self.pending
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner)
                        .take();
                    return Ok(());
                },
                Append::Snapshot(history) => history,
            }
        } else {
            history
        };
        session.sync_after_reply = self
            .save(history, Step::Answer(&mut session.state))
            .await
            .map_err(|_| out::failure(STORAGE))?;
        session.state = self
            .pending
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .take()
            .ok_or_else(wire::Error::internal_error)?
            .state;
        Ok(())
    }

    pub(super) fn recover(&self, session: &mut Session) -> bool {
        let Some(pending) = self
            .pending
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .take()
        else {
            return false;
        };
        if pending.state.history.is_empty() {
            return false;
        }
        session.state = pending.state;
        true
    }
}

// A resumed chat without a saved first turn may receive the interrupted
// first prompt again, quoted in the host's recent starts. Keep the other
// instructions and the original user blocks, including attachments.
pub(super) fn omit_start_memory(message: &mut ChatMessage) {
    let ChatMessage::User { content, .. } = message else {
        return;
    };
    let text = match content {
        UserContent::Text(text) => text,
        UserContent::Multimodal(parts) => {
            let Some(ContentPart::Text(text)) = parts.first_mut() else {
                return;
            };
            text
        },
    };
    let Some((note, _)) = crate::context::split(text) else {
        return;
    };
    let Some((tag, body)) = note
        .strip_suffix("</sheprd>")
        .and_then(|n| n.split_once(">\n"))
    else {
        return;
    };
    let Some((before, after)) = body.split_once("<memory>\n") else {
        return;
    };
    let Some((_, after)) = after.split_once("</memory>\n") else {
        return;
    };
    let Some((tag, _)) = tag.rsplit_once(" sum=\"") else {
        return;
    };
    let body = format!("{before}<memory>\nMemory omitted on resume.\n</memory>\n{after}");
    let updated = format!(
        "{tag} sum=\"{:016x}\">\n{body}</sheprd>",
        crate::context::checksum(&body)
    );
    let start = text.len() - text.trim_start().len();
    text.replace_range(start..start + note.len(), &updated);
}

pub(super) fn strip_notes(messages: &mut [ChatMessage]) {
    fn strip(text: &mut String) {
        let mut rest = text.as_str();
        while let Some((_, tail)) = crate::context::split(rest) {
            rest = tail;
        }
        if rest.len() != text.len() {
            *text = rest.to_owned();
        }
    }
    for message in messages {
        let ChatMessage::User { content, name } = message else {
            continue;
        };
        *name = None;
        match content {
            UserContent::Text(text) => strip(text),
            UserContent::Multimodal(parts) => {
                for part in parts {
                    if let ContentPart::Text(text) = part {
                        strip(text);
                    }
                }
            },
        }
    }
}

#[cfg(test)]
mod tests;
