//! Track contiguous groups of messages by the concrete destination that
//! owns their private replay state. A fallback does not own the primary's
//! prefix, and a returning primary does not own a fallback's tool calls.

use {
    crate::Host,
    moonkit_llm::ChatMessage,
    std::{
        borrow::Cow,
        collections::{HashMap, HashSet},
    },
};

/// Prepare history for a separately authorized model or account. Keep
/// conversational text, tool payloads, pairings and images. Remove hidden
/// reasoning, provider metadata, raw diagnostics and original wire IDs.
/// Consent to share the remaining content is the host's responsibility.
pub fn portable_history(messages: &mut [ChatMessage]) {
    sanitize(messages, |_| true);
}

fn sanitize(messages: &mut [ChatMessage], foreign: impl Fn(usize) -> bool) {
    let mut used = HashSet::new();
    for message in messages.iter() {
        if let ChatMessage::Assistant { tool_calls, .. } = message {
            used.extend(tool_calls.iter().map(|call| call.id.clone()));
        }
        if let ChatMessage::Tool { tool_call_id, .. } = message {
            used.insert(tool_call_id.clone());
        }
    }
    let mut serial = 0usize;
    let mut fresh = || loop {
        let candidate = format!("call_mk_{serial}");
        serial += 1;
        if used.insert(candidate.clone()) {
            break candidate;
        }
    };
    let mut ids = HashMap::new();
    for (index, message) in messages.iter_mut().enumerate() {
        if !foreign(index) {
            continue;
        }
        match message {
            ChatMessage::Assistant {
                reasoning,
                tool_calls,
                ..
            } => {
                *reasoning = None;
                for call in tool_calls {
                    call.metadata = None;
                    call.argument_diagnostic = None;
                    let id = fresh();
                    ids.insert(std::mem::replace(&mut call.id, id.clone()), id);
                }
            },
            ChatMessage::Tool { tool_call_id, .. } => {
                *tool_call_id = ids.remove(tool_call_id).unwrap_or_else(&mut fresh);
            },
            ChatMessage::System { .. } | ChatMessage::User { .. } => {},
        }
    }
}

/// A run's first messages belong to slot zero. Slots distinguish even two
/// instances with identical model names. Never use a bare model ID here.
#[derive(Clone, Default)]
pub(super) struct Origins {
    switches: Vec<(usize, usize)>,
    /// How many messages come from earlier runs.
    past: usize,
}

impl Origins {
    /// Owns messages that no destination of the run may see in full.
    pub const NOBODY: usize = usize::MAX;

    pub fn new(past: usize) -> Self {
        Self {
            switches: Vec::new(),
            past,
        }
    }

    pub fn past(&self) -> usize {
        self.past
    }

    pub fn current(&self) -> usize {
        self.switches.last().map_or(0, |&(_, slot)| slot)
    }

    /// The slot that owns the message at `index`.
    pub fn owner(&self, index: usize) -> usize {
        let before = self.switches.partition_point(|&(start, _)| start <= index);
        before.checked_sub(1).map_or(0, |n| self.switches[n].1)
    }

    /// Every slot that owns part of the history.
    pub fn owners(&self) -> impl Iterator<Item = usize> + '_ {
        let slots = self.switches.iter().map(|&(_, slot)| slot);
        std::iter::once(0).chain(slots.filter(|slot| *slot != Self::NOBODY))
    }

    pub fn answered(&mut self, start: usize, slot: usize) {
        if self.current() != slot {
            self.switches.push((start, slot));
        }
    }

    pub fn remove(&mut self, index: usize) {
        for (start, _) in &mut self.switches {
            if *start > index {
                *start -= 1;
            }
        }
    }

    pub fn owns_suffix(&self, start: usize, slot: usize) -> bool {
        self.current() == slot && self.switches.last().is_none_or(|&(at, _)| at <= start)
    }

    pub fn view<'a>(&self, messages: &'a [ChatMessage], slot: usize) -> Cow<'a, [ChatMessage]> {
        if self.switches.is_empty() && slot == 0 {
            return Cow::Borrowed(messages);
        }
        let mut copy = messages.to_vec();
        self.prepare(&mut copy, slot);
        Cow::Owned(copy)
    }

    /// [Self::view] for a request, which also lacks what the host hid from
    /// other destinations in earlier runs.
    pub fn request<'a>(
        &self,
        host: &dyn Host,
        messages: &'a [ChatMessage],
        slot: usize,
    ) -> Cow<'a, [ChatMessage]> {
        let mut view = self.view(messages, slot);
        if matches!(view, Cow::Borrowed(_)) {
            return view;
        }
        let ends = self.switches.iter().map(|&(start, _)| start);
        let mut from = 0;
        for end in ends.chain([self.past]).map(|end| end.min(self.past)) {
            if from < end && self.owner(from) != slot {
                host.strip_notes(&mut view.to_mut()[from..end]);
            }
            from = from.max(end);
        }
        view
    }

    pub fn prepare(&self, messages: &mut [ChatMessage], slot: usize) {
        if self.switches.is_empty() && slot == 0 {
            return;
        }
        sanitize(messages, |index| self.owner(index) != slot);
    }
}
