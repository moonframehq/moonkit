//! Split reasoning even when a tag straddles provider frames. Only defer an
//! ambiguous tag prefix. Never rescan the accumulated response per token.

use crate::response_sanitizer::{INTERNAL_TAGS, STANDALONE_PIPE_TOKENS};

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Channel {
    Text,
    Reasoning,
}

// Ranges point into the transcript. Never keep a second copy of the
// accumulated response or a queued String per token.
pub(super) struct Span {
    pub channel: Channel,
    pub range: std::ops::Range<usize>,
}

#[derive(Default)]
pub(super) struct Deltas<const STREAM: bool> {
    pub text: String,
    pub reasoning: String,
    pub spans: Vec<Span>,
    pending: String,
    close: Option<String>,
}

impl<const STREAM: bool> Deltas<STREAM> {
    fn emit(&mut self, text: &str) {
        if self.close.is_some() {
            self.thought(text);
        } else {
            self.append(Channel::Text, text);
        }
    }

    pub fn thought(&mut self, text: &str) {
        self.append(Channel::Reasoning, text);
    }

    fn append(&mut self, channel: Channel, text: &str) {
        if text.is_empty() {
            return;
        }
        let transcript = match channel {
            Channel::Text => &mut self.text,
            Channel::Reasoning => &mut self.reasoning,
        };
        let start = transcript.len();
        transcript.push_str(text);
        if !STREAM {
            return;
        }
        if let Some(last) = self.spans.last_mut()
            && last.channel == channel
        {
            last.range.end = transcript.len();
            return;
        }
        self.spans.push(Span {
            channel,
            range: start..transcript.len(),
        });
    }

    pub fn push(&mut self, delta: &str) {
        if self.pending.is_empty() && !delta.contains('<') {
            self.emit(delta);
            return;
        }
        let mut chunk = std::mem::take(&mut self.pending);
        let mut rest = if chunk.is_empty() {
            delta
        } else {
            chunk.push_str(delta);
            chunk.as_str()
        };
        while let Some(start) = rest.find('<') {
            self.emit(&rest[..start]);
            rest = &rest[start..];
            let scan = &rest[..rest.floor_char_boundary(rest.len().min(513))];
            let Some(end) = scan.find('>') else {
                // A mathematical '<' should not hold back the whole answer.
                if rest.len() <= 512 && self.possible_tag(rest) {
                    self.pending.push_str(rest);
                    return;
                }
                self.emit("<");
                rest = &rest[1..];
                continue;
            };
            let tag = &rest[..=end];
            if self.close.as_deref() == Some(tag) {
                self.close = None;
            } else if self.close.is_none()
                && let Some(close) = closing_tag(tag)
            {
                self.close = Some(close);
            } else if !STANDALONE_PIPE_TOKENS.contains(&tag) {
                self.emit("<");
                rest = &rest[1..];
                continue;
            }
            rest = &rest[end + 1..];
        }
        self.emit(rest);
    }

    fn possible_tag(&self, prefix: &str) -> bool {
        if let Some(end) = &self.close {
            return end.starts_with(prefix);
        }
        let name = prefix
            .trim_start_matches('<')
            .trim_start_matches('|')
            .trim_end_matches('|');
        let name = name
            .split_once(|c: char| c.is_ascii_whitespace())
            .map_or(name, |(name, _)| name)
            .to_ascii_lowercase();
        STANDALONE_PIPE_TOKENS.iter().any(|t| t.starts_with(prefix))
            || INTERNAL_TAGS.iter().any(|tag| tag.starts_with(&name))
    }

    pub fn finish(&mut self) {
        let pending = std::mem::take(&mut self.pending);
        self.emit(&pending);
    }
}

fn closing_tag(tag: &str) -> Option<String> {
    let inner = &tag[1..tag.len() - 1];
    let pipe = inner.strip_prefix('|').and_then(|s| s.strip_suffix('|'));
    let name = pipe.unwrap_or(inner).split_ascii_whitespace().next()?;
    // Tool wrappers must survive until the text tool parser has run.
    if matches!(name, "function_call" | "invoke" | "tool_calls" | "tool_use")
        || !INTERNAL_TAGS.contains(&name.to_ascii_lowercase().as_str())
    {
        return None;
    }
    Some(if pipe.is_some() {
        format!("<|/{name}|>")
    } else {
        format!("</{name}>")
    })
}
