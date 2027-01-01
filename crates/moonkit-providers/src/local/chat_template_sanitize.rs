//! Chat-template delimiter stripping and prompt-content sanitization for local LLM backends.
//!
//! Local inference backends (GGUF / llama.cpp and MLX) serialize conversations into raw
//! prompt strings using model-family delimiters (`<|im_start|>`, `[INST]`, `<|system|>`,
//! `<|start_header_id|>`, etc.). Stripping both turn-closing and role-opening delimiters
//! from model output—and neutralizing them inside serialized message content—prevents
//! generated text or untrusted inputs from smuggling chat-template role boundaries.

use std::borrow::Cow;

/// Common chat-template stop, end-of-turn, and role-boundary delimiters across
/// ChatML, Llama 2/3, Mistral, Phi, Zephyr, DeepSeek, Gemma, and GPT-style templates.
pub(crate) const CHAT_TEMPLATE_DELIMITERS: &[&str] = &[
    // Stop / end-of-turn tokens
    "<|im_end|>",                        // ChatML (Qwen, Yi, Kimi)
    "<|eot_id|>",                        // Llama 3
    "<|eom_id|>",                        // Llama 3.1/3.2 end-of-message
    "</s>",                              // Llama 2, Mistral, SentencePiece
    "<|end|>",                           // Phi
    "<|endoftext|>",                     // GPT-2, Qwen
    "<|EOT|>",                           // DeepSeek Coder / v2
    "<|end\u{2581}of\u{2581}sentence|>", // DeepSeek
    "<end_of_turn>",                     // Gemma
    // Role-opening / role-switching / header delimiters
    "<|im_start|>",                        // ChatML
    "[INST]",                              // Llama 2, Mistral
    "[/INST]",                             // Llama 2, Mistral
    "<<SYS>>",                             // Llama 2
    "<</SYS>>",                            // Llama 2
    "<|system|>",                          // Phi, Zephyr, TinyLlama
    "<|user|>",                            // Phi, Zephyr, TinyLlama
    "<|assistant|>",                       // Phi, Zephyr, TinyLlama
    "<|tool|>",                            // Phi, tool-calling variants
    "<|begin_of_text|>",                   // Llama 3
    "<|start_header_id|>",                 // Llama 3
    "<|end_header_id|>",                   // Llama 3
    "<|begin\u{2581}of\u{2581}sentence|>", // DeepSeek
    "<|User|>",                            // DeepSeek
    "<|Assistant|>",                       // DeepSeek
    "<start_of_turn>",                     // Gemma
];

/// Strip chat-template stop and role-boundary delimiters from model output by
/// truncating at the earliest recognized delimiter.
///
/// Returns `(cleaned_text, delimiter_matched)` so streaming callers can stop
/// emitting subsequent chunks once a delimiter is encountered.
#[must_use]
pub fn strip_chat_template_tokens_checked(text: &str) -> (String, bool) {
    let earliest = CHAT_TEMPLATE_DELIMITERS
        .iter()
        .filter_map(|token| text.find(token))
        .min();

    match earliest {
        Some(pos) => (text[..pos].trim_end().to_string(), true),
        None => (text.trim_end().to_string(), false),
    }
}

/// Strip chat-template stop and role-boundary delimiters from model output.
#[must_use]
pub fn strip_chat_template_tokens(text: &str) -> String {
    strip_chat_template_tokens_checked(text).0
}

/// Remove any embedded chat-template delimiters from message content before
/// string-based prompt serialization.
///
/// Uses a single linear-time stack scan (`O(content.len())`) so deeply nested
/// sequences (e.g. `<|<|im_end|>im_start|>` or repeated `<|im_en` + `d|>`)
/// cannot reassemble into a delimiter or trigger quadratic CPU usage.
#[must_use]
pub fn sanitize_template_content(content: &str) -> Cow<'_, str> {
    if !CHAT_TEMPLATE_DELIMITERS
        .iter()
        .any(|token| content.contains(token))
    {
        return Cow::Borrowed(content);
    }

    let mut out = String::with_capacity(content.len());
    for ch in content.chars() {
        out.push(ch);
        // Every delimiter in CHAT_TEMPLATE_DELIMITERS ends with '>' or ']'.
        if matches!(ch, '>' | ']') {
            while let Some(matched) = CHAT_TEMPLATE_DELIMITERS
                .iter()
                .find(|token| out.ends_with(**token))
            {
                let new_len = out.len() - matched.len();
                out.truncate(new_len);
            }
        }
    }
    Cow::Owned(out)
}

/// Incremental streaming filter that catches chat-template delimiters even when
/// they are split across multiple BPE/token chunks.
#[derive(Debug, Default)]
pub struct ChatTemplateStreamFilter {
    pending: String,
    stopped: bool,
}

impl ChatTemplateStreamFilter {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Feed the next decoded token piece.
    ///
    /// Returns `(safe_text_to_emit, hit_delimiter)`. Once `hit_delimiter` is
    /// `true`, the caller should stop streaming and discard further tokens.
    pub fn push(&mut self, piece: &str) -> (String, bool) {
        if self.stopped {
            return (String::new(), true);
        }

        self.pending.push_str(piece);

        if let Some(pos) = CHAT_TEMPLATE_DELIMITERS
            .iter()
            .filter_map(|token| self.pending.find(token))
            .min()
        {
            let emit = self.pending[..pos].trim_end().to_string();
            self.pending.clear();
            self.stopped = true;
            return (emit, true);
        }

        // Retain the longest suffix that is a prefix of any known delimiter so a
        // delimiter split across consecutive pieces cannot slip through.
        let max_len = CHAT_TEMPLATE_DELIMITERS
            .iter()
            .map(|token| token.len())
            .max()
            .unwrap_or(0);
        let search_start = self.pending.len().saturating_sub(max_len);

        let keep_from = self
            .pending
            .char_indices()
            .filter(|(idx, _)| *idx >= search_start)
            .find_map(|(idx, _)| {
                let tail = &self.pending[idx..];
                CHAT_TEMPLATE_DELIMITERS
                    .iter()
                    .any(|token| token.starts_with(tail))
                    .then_some(idx)
            });

        match keep_from {
            Some(idx) => {
                let emit = self.pending[..idx].to_string();
                self.pending = self.pending[idx..].to_string();
                (emit, false)
            },
            None => (std::mem::take(&mut self.pending), false),
        }
    }

    /// Flush any remaining buffered text at end-of-stream.
    #[must_use]
    pub fn finish(&mut self) -> String {
        if self.stopped {
            return String::new();
        }
        std::mem::take(&mut self.pending).trim_end().to_string()
    }
}

#[cfg(test)]
mod tests;
