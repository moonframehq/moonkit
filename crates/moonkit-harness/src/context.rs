mod bound;

use {
    crate::Result,
    moonkit_llm::{ChatMessage, ContentPart, UserContent},
    std::borrow::Cow,
};
/// Encoded data URIs are copied by hooks and providers independently of
/// vision token costs. Bound both the individual attachment and the prompt.
pub const MAX_IMAGE_URL_BYTES: usize = 8 * 1024 * 1024;
const MAX_PROMPT_IMAGE_BYTES: usize = 16 * 1024 * 1024;
const MAX_PROMPT_IMAGES: usize = 16;

#[derive(Default)]
pub struct ImageBudget {
    bytes: usize,
    count: usize,
}

impl ImageBudget {
    /// A refused attachment consumes no space in the remaining budget.
    #[must_use]
    pub fn reserve(&mut self, url_bytes: usize) -> bool {
        if url_bytes > MAX_IMAGE_URL_BYTES
            || url_bytes > MAX_PROMPT_IMAGE_BYTES - self.bytes
            || self.count >= MAX_PROMPT_IMAGES
        {
            return false;
        }
        self.bytes += url_bytes;
        self.count += 1;
        true
    }
}

pub(crate) const TOOL_RESULT_COMPACTION_PLACEHOLDER: &str =
    "[tool result compacted to preserve context budget]";
pub(crate) const TOOL_RESULT_COMPACTION_MIN_BYTES: usize = 200;

#[must_use]
pub(crate) fn estimate_prompt_text_tokens(text: &str) -> usize {
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return 0;
    }
    trimmed.len().div_ceil(4).max(1)
}

#[must_use]
pub(crate) fn estimate_message_tokens(message: &ChatMessage) -> usize {
    let ChatMessage::User {
        content: UserContent::Multimodal(parts),
        name,
    } = message
    else {
        return estimate_prompt_text_tokens(&message.to_openai_value().to_string());
    };

    // Vision providers charge for visual input, not the base64 transport.
    // Budget per image until a provider-specific count is available. Keep
    // charging the serialized text, including names and JSON escaping.
    const ESTIMATED_TOKENS_PER_IMAGE: usize = 2_048;
    let text: Vec<_> = parts
        .iter()
        .filter(|part| matches!(part, ContentPart::Text(_)))
        .cloned()
        .collect();
    let image_count = parts.len() - text.len();
    let text_message = ChatMessage::User {
        content: UserContent::Multimodal(text),
        name: name.clone(),
    };
    estimate_prompt_text_tokens(&text_message.to_openai_value().to_string())
        .saturating_add(image_count.saturating_mul(ESTIMATED_TOKENS_PER_IMAGE))
}

fn estimate_prompt_tokens(messages: &[ChatMessage], tool_schemas: &[serde_json::Value]) -> usize {
    let message_tokens: usize = messages.iter().map(estimate_message_tokens).sum();
    let tool_tokens: usize = tool_schemas
        .iter()
        .map(|schema| estimate_prompt_text_tokens(&schema.to_string()))
        .sum();
    message_tokens.saturating_add(tool_tokens)
}

pub(crate) fn compact_tool_results_oldest_first_in_place(
    messages: &mut [ChatMessage],
    tokens_needed: usize,
) -> usize {
    if tokens_needed == 0 {
        return 0;
    }

    let mut reduced = 0;
    for message in messages.iter_mut() {
        if reduced >= tokens_needed {
            break;
        }

        let ChatMessage::Tool { content, .. } = message else {
            continue;
        };
        if content.len() < TOOL_RESULT_COMPACTION_MIN_BYTES {
            continue;
        }
        let before = estimate_message_tokens(message);
        if let ChatMessage::Tool { content, .. } = message {
            *content = TOOL_RESULT_COMPACTION_PLACEHOLDER.into();
        }
        let saved = before.saturating_sub(estimate_message_tokens(message));
        reduced = reduced.saturating_add(saved);
    }

    reduced
}

fn fits_image_budget(budget: &mut ImageBudget, part: &ContentPart) -> bool {
    match part {
        ContentPart::Text(_) => true,
        ContentPart::Image { media_type, data } => budget.reserve(
            "data:;base64,"
                .len()
                .saturating_add(media_type.len())
                .saturating_add(data.len()),
        ),
    }
}

/// Drop older attachments before cloning history. The current user input
/// either fits in full or fails, including after a hook rewrites it.
pub(super) fn trim_images(
    messages: &mut [ChatMessage],
    history_len: usize,
) -> Result<OmittedImages> {
    let mut omitted = OmittedImages::default();
    let mut budget = ImageBudget::default();
    for (index, message) in messages.iter_mut().enumerate().rev() {
        let ChatMessage::User {
            content: UserContent::Multimodal(parts),
            ..
        } = message
        else {
            continue;
        };
        for (position, part) in parts.iter_mut().enumerate().rev() {
            if fits_image_budget(&mut budget, part) {
                continue;
            }
            if index >= history_len {
                return Err(moonkit_llm::Error::ContextLengthExceeded.into());
            }
            let old = std::mem::replace(part, omitted_image());
            omitted.0.push((index, position, old));
        }
    }
    Ok(omitted)
}

/// Images evicted from a request are restored to the private transcript.
/// Only the prefix before the current turn can be evicted.
#[derive(Default, Clone)]
pub(super) struct OmittedImages(Vec<(usize, usize, ContentPart)>);

fn omitted_image() -> ContentPart {
    ContentPart::Text("[Earlier image omitted to fit the image budget]".into())
}

impl OmittedImages {
    /// Where they are, as message and part. The images stay out.
    pub fn positions(&self) -> Vec<(usize, usize)> {
        self.0
            .iter()
            .map(|&(index, part, _)| (index, part))
            .collect()
    }

    /// Omit exactly these images again. None if one of them is not there.
    pub fn take(messages: &mut [ChatMessage], positions: &[(usize, usize)]) -> Option<Self> {
        let mut omitted = Self::default();
        for &(index, position) in positions {
            let ChatMessage::User {
                content: UserContent::Multimodal(parts),
                ..
            } = messages.get_mut(index)?
            else {
                return None;
            };
            let part = parts.get_mut(position)?;
            if matches!(part, ContentPart::Text(_)) {
                return None;
            }
            let old = std::mem::replace(part, omitted_image());
            omitted.0.push((index, position, old));
        }
        Some(omitted)
    }

    /// The message at `index` with its images.
    pub fn original<'a>(&self, index: usize, message: &'a ChatMessage) -> Cow<'a, ChatMessage> {
        let mut message = Cow::Borrowed(message);
        for (_, position, old) in self.0.iter().filter(|(at, ..)| *at == index) {
            put_back(message.to_mut(), *position, old.clone());
        }
        message
    }

    pub fn restore_snapshot(&self, history: &mut Cow<'_, [ChatMessage]>) {
        if !self.0.is_empty() {
            self.clone().restore(history.to_mut());
        }
    }

    pub fn restore(self, history: &mut [ChatMessage]) {
        for (index, position, old) in self.0 {
            if let Some(message) = history.get_mut(index) {
                put_back(message, position, old);
            }
        }
    }
}

fn put_back(message: &mut ChatMessage, position: usize, old: ContentPart) {
    if let ChatMessage::User {
        content: UserContent::Multimodal(parts),
        ..
    } = message
        && let Some(slot) = parts.get_mut(position)
    {
        *slot = old;
    }
}

pub(super) fn images(messages: &[ChatMessage]) -> Result<bool> {
    let mut budget = ImageBudget::default();
    for message in messages {
        if let ChatMessage::User {
            content: UserContent::Multimodal(parts),
            ..
        } = message
            && !parts
                .iter()
                .all(|part| fits_image_budget(&mut budget, part))
        {
            return Err(moonkit_llm::Error::ContextLengthExceeded.into());
        }
    }
    Ok(budget.count > 0)
}

pub(super) fn budget(
    messages: &mut [ChatMessage],
    schemas: &[serde_json::Value],
    window: u32,
    threshold: f32,
) -> bool {
    if window == 0 {
        return true;
    }
    let target = window as usize * 75 / 100;
    let ratio = if (0.1..=0.95).contains(&threshold) {
        threshold
    } else {
        0.95
    };
    let cap = (window as f64 * f64::from(ratio)).round() as usize;
    let cap = cap.min((window as usize).saturating_mul(90) / 100);
    if bound::fits(messages, schemas, target.min(cap)) {
        return true;
    }
    let tokens = estimate_prompt_tokens(messages, schemas);
    let saved = compact_tool_results_oldest_first_in_place(messages, tokens.saturating_sub(target));
    tokens.saturating_sub(saved) <= cap
}

#[cfg(test)]
mod tests;
