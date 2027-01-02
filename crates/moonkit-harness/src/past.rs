//! The conversation that a run continues. Its messages stay in the log as
//! they are. Whoever may not see all of one gets a view without the rest.
use std::{borrow::Cow, fmt, time::Duration};

use moonkit_llm::ChatMessage;

use crate::{
    Host, Result, StateError,
    cooldown::Destination,
    history::Origins,
    transcript::{Edit, Owners, Transcript},
};

/// How far to look for the next unchanged message after a changed one.
const EDIT_REACH: usize = 64;

/// A conversation as its log tells it, for the run that continues it. The
/// default is an empty one.
#[derive(Clone, Default)]
pub struct Past {
    transcript: Transcript,
    messages: Vec<ChatMessage>,
    owners: Owners,
    pub(super) spent: Duration,
}

impl Past {
    /// Read the log that the last run ended with. `transcript` is the one from
    /// [crate::RunRecorder::finished] or [crate::RunState::close_recorded],
    /// and `log` has exactly its [Transcript::entries] records, in order. End
    /// an interrupted run with the latter first, or its open calls are lost.
    pub fn from_log<R: AsRef<[u8]>>(
        transcript: &Transcript,
        log: impl IntoIterator<Item = R>,
    ) -> Result<Self, StateError> {
        let replay = transcript.replay(log)?;
        Ok(Self {
            transcript: transcript.continued(),
            messages: replay.messages,
            owners: replay.owners,
            spent: Duration::ZERO,
        })
    }

    /// Count active time of this run that was spent before any state of it
    /// was saved, such as in a first request whose answer was lost. Like
    /// [crate::RunState::spend], it leaves the timeout as it is.
    pub fn spend(&mut self, active: Duration) {
        self.spent = self.spent.saturating_add(active);
    }

    /// Put the past before `messages` and let the host prepare both. It sees
    /// what the primary will, and only its changes are logged.
    pub(super) async fn begin(
        mut self,
        messages: &mut Vec<ChatMessage>,
        host: &dyn Host,
        destinations: &[Destination],
    ) -> Result<(Transcript, Origins)> {
        self.transcript.begin(destinations)?;
        self.owners.begin(destinations.to_vec());
        if self.messages.is_empty() {
            host.before_agent_start(messages).await?;
            return Ok((self.transcript, Origins::default()));
        }
        let origins = self.owners.origins(0, self.messages.len());
        let prompt = std::mem::take(messages);
        let before = origins.request(host, &self.messages, 0);
        let mut now = before.to_vec();
        now.extend_from_slice(&prompt);
        host.before_agent_start(&mut now).await?;
        let unchanged = now
            .iter()
            .rev()
            .zip(prompt.iter().rev())
            .take_while(|(now, prompt)| now == prompt)
            .count();
        let rest = now.split_off(now.len() - unchanged);
        let mut edits = edits(&before, &now);
        // The view gives calls of others new IDs, so a call and its result
        // must both come from it, or neither.
        if matches!(before, Cow::Owned(_))
            && edits
                .iter()
                .any(|(old, edit)| edit.has_calls(&before[*old..]))
        {
            let all = Edit {
                at: 0,
                removed: before.len(),
                added: now,
            };
            edits = vec![(0, all)];
        }
        for (_, edit) in edits {
            self.transcript.edit(&edit)?;
            self.owners.edit(&edit);
            let end = edit.at + edit.removed;
            self.messages.splice(edit.at..end, edit.added);
        }
        self.transcript.skip(self.messages.len());
        let origins = self.owners.origins(0, self.messages.len());
        self.messages.extend(rest);
        *messages = self.messages;
        Ok((self.transcript, origins))
    }
}

/// What turns `before` into `now`, in order, each with where it begins in
/// `before`. Not always the least, but one
/// changed message never costs those after it.
fn edits(before: &[ChatMessage], now: &[ChatMessage]) -> Vec<(usize, Edit)> {
    let mut edits = Vec::new();
    let (mut old, mut new) = (0, 0);
    while old < before.len() || new < now.len() {
        if old < before.len() && now.get(new) == Some(&before[old]) {
            old += 1;
            new += 1;
            continue;
        }
        let (removed, added) = next_same(&before[old..], &now[new..]);
        edits.push((old, Edit {
            at: new,
            removed,
            added: now[new..new + added].to_vec(),
        }));
        old += removed;
        new += added;
    }
    edits
}

/// How many messages of each side come before the next one they share.
fn next_same(before: &[ChatMessage], now: &[ChatMessage]) -> (usize, usize) {
    for distance in 1..=EDIT_REACH {
        for removed in 0..=distance {
            let added = distance - removed;
            if let (Some(old), Some(new)) = (before.get(removed), now.get(added))
                && old == new
            {
                return (removed, added);
            }
        }
    }
    (before.len(), now.len())
}

impl fmt::Debug for Past {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Past")
            .field("messages", &self.messages.len())
            .field("spent", &self.spent)
            .finish_non_exhaustive()
    }
}
