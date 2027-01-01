//! A storage boundary for one concrete model attempt. Save only complete
//! tool batches and successful answers to provider history. The interrupted
//! transcript suffix is kept separately by journal.rs for display only.

use std::{path::PathBuf, sync::Mutex};

use {
    acp::v1 as wire,
    moonkit_harness::Error,
    moonkit_llm::{ChatMessage, ContentPart, UserContent},
};

use super::{Session, out, routing::Destination, session::State};

pub(super) const STORAGE: &str =
    "Could not save the completed step. Check the workspace before repeating any tool actions.";
pub(super) const INTERRUPTED: &str = "The previous turn stopped after using tools. Completed steps were saved. Check their results before repeating actions.";

struct Pending {
    path: PathBuf,
    state: State,
}

enum Step<'a> {
    Tools,
    Answer(&'a mut State),
}

#[derive(Default)]
pub(super) struct Continuation(Mutex<Option<Pending>>);

impl Continuation {
    pub(super) fn begin(
        &self,
        session: &mut Session,
        destination: Destination,
        choice: &str,
        scope: Option<String>,
    ) -> Result<(), wire::Error> {
        // Keep only the small header until the first complete checkpoint.
        // The previous turn remains intact if this attempt fails early.
        let mut state = session.state.header();
        state.history_origin = Some(destination);
        state.history_choice = Some(choice.into());
        state.history_scope = scope;
        *self.0.lock().map_err(|_| wire::Error::internal_error())? = Some(Pending {
            path: session.path.clone(),
            state,
        });
        Ok(())
    }

    async fn save(&self, history: Vec<ChatMessage>, step: Step<'_>) -> Result<bool, wire::Error> {
        let (path, mut state, pipeline) = {
            let mut guard = self.0.lock().map_err(|_| wire::Error::internal_error())?;
            let pending = guard.as_mut().ok_or_else(wire::Error::internal_error)?;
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
        let mut guard = self.0.lock().map_err(|_| wire::Error::internal_error())?;
        let pending = guard.as_mut().ok_or_else(wire::Error::internal_error)?;
        Session::publish(&pending.path, file?, pipeline)?;
        pending.state = state;
        Ok(pipeline)
    }

    pub(super) async fn checkpoint(
        &self,
        messages: &[ChatMessage],
    ) -> moonkit_harness::Result<(PathBuf, Option<String>)> {
        let fail = || Error::Blocked(STORAGE.into());
        self.save(messages.to_vec(), Step::Tools)
            .await
            .map_err(|_| fail())?;
        let guard = self.0.lock().map_err(|_| fail())?;
        let pending = guard.as_ref().ok_or_else(fail)?;
        Ok((pending.path.clone(), pending.state.checkpoint.clone()))
    }

    pub(super) async fn commit(
        &self,
        session: &mut Session,
        history: Vec<ChatMessage>,
    ) -> Result<(), wire::Error> {
        session.sync_after_reply = self
            .save(history, Step::Answer(&mut session.state))
            .await
            .map_err(|_| out::failure(STORAGE))?;
        session.state = self
            .0
            .lock()
            .map_err(|_| wire::Error::internal_error())?
            .take()
            .ok_or_else(wire::Error::internal_error)?
            .state;
        Ok(())
    }

    pub(super) fn recover(&self, session: &mut Session) -> bool {
        let Some(pending) = self.0.lock().ok().and_then(|mut p| p.take()) else {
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
mod tests {
    use super::*;

    #[tokio::test]
    async fn only_plain_followups_overlap_the_directory_sync() -> anyhow::Result<()> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("session.json");
        let mut previous: State = serde_json::from_value(serde_json::json!({
            "cwd": "/work", "version": 1, "history": []
        }))?;
        let answer = vec![ChatMessage::user("hello"), ChatMessage::assistant("hi")];
        let start = |state: &mut State| {
            Continuation(Mutex::new(Some(Pending {
                path: path.clone(),
                state: state.header(),
            })))
        };
        for (warm, interrupted) in [(false, false), (true, false), (true, true)] {
            previous.history = if warm {
                answer.clone()
            } else {
                vec![]
            };
            previous.interrupted = interrupted;
            let turn = start(&mut previous);
            let deferred = turn
                .save(answer.clone(), Step::Answer(&mut previous))
                .await
                .map_err(|_| anyhow::anyhow!(STORAGE))?;
            assert_eq!(deferred, warm && !interrupted);
            let saved: State = serde_json::from_slice(&std::fs::read(&path)?)?;
            assert_eq!(saved.history, answer);
            if deferred {
                super::super::journal::sync_parent(&path)?;
            }
        }
        previous.interrupted = false;
        let tools = start(&mut previous);
        for step in [Step::Tools, Step::Answer(&mut previous)] {
            let deferred = tools
                .save(answer.clone(), step)
                .await
                .map_err(|_| anyhow::anyhow!(STORAGE))?;
            assert!(!deferred);
        }
        Ok(())
    }

    #[test]
    fn recovery_preserves_the_verified_role_and_literal_user_markup() {
        let body = "<role>Reviewer</role>\n<memory>\nprevious prompt\n</memory>\nInstructions\n";
        let user = "new words <memory>\nliteral\n</memory>";
        let mut message = ChatMessage::user(format!(
            "<sheprd device=\"phone_app\" sum=\"{:016x}\">\n{body}</sheprd>\n{user}",
            crate::context::checksum(body)
        ));
        omit_start_memory(&mut message);
        let ChatMessage::User {
            content: UserContent::Text(text),
            ..
        } = &message
        else {
            panic!("lost user message");
        };
        assert!(
            text.contains("phone_app")
                && text.contains("Reviewer")
                && text.contains("Instructions")
        );
        assert!(!text.contains("previous prompt"));
        strip_notes(std::slice::from_mut(&mut message));
        assert_eq!(message, ChatMessage::user(user));
    }

    #[test]
    fn only_verified_sheprd_prefixes_are_removed_from_portable_history() {
        let note = "private chat settings\n";
        let tagged = format!(
            "<sheprd sum=\"{:016x}\">\n{note}</sheprd>\n",
            crate::context::checksum(note)
        );
        let literal = "<sheprd sum=\"wrong\">\nuser example\n</sheprd>";
        let mut messages = [
            ChatMessage::user(format!("{tagged}{tagged}question")),
            ChatMessage::user_multimodal(vec![ContentPart::Text(format!("{tagged}next"))]),
            ChatMessage::user(literal),
        ];
        strip_notes(&mut messages);
        assert_eq!(messages[0], ChatMessage::user("question"));
        assert_eq!(
            messages[1],
            ChatMessage::user_multimodal(vec![ContentPart::Text("next".into())])
        );
        assert_eq!(messages[2], ChatMessage::user(literal));
    }
}
