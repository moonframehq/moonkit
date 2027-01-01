//! Strip internal XML tags and special tokens from LLM responses.
//!
//! Some models leak internal reasoning tags (`<thinking>`, `<reflection>`, etc.)
//! or special control tokens (`<|eot_id|>`, `<|im_end|>`, etc.) into their
//! responses. This module strips them to produce clean user-facing text.
//!
//! The stripping is done with hand-rolled string scanning (no regex) to match
//! the existing `strip_base64_blobs` pattern in `runner.rs`.

use moonkit_llm::ToolCall;

/// Known internal XML tags that should be stripped from LLM responses.
pub(super) const INTERNAL_TAGS: &[&str] = &[
    "thinking",
    "think",
    "reflection",
    "inner_monologue",
    "scratchpad",
    "reasoning",
    "analysis",
    "self_reflection",
    "meta",
    "internal_thought",
    "function_call",
    "tool_use",
    "invoke",
    "tool_calls",
];

/// Standalone pipe tokens that should be stripped.
pub(super) const STANDALONE_PIPE_TOKENS: &[&str] = &[
    "<|eot_id|>",
    "<|end|>",
    "<|im_end|>",
    "<|im_start|>",
    "<|begin_of_text|>",
    "<|end_of_text|>",
    "<|python_tag|>",
    "<|eom_id|>",
    "<|start_header_id|>",
    "<|end_header_id|>",
];

/// Tags used for tool call recovery.
const TOOL_CALL_TAGS: &[&str] = &["function_call", "tool_call"];

/// Main entry point: chain all stripping passes and trim the result.
pub fn clean_response(text: &str) -> String {
    // Every stripping pass matches a tag. Ordinary prose only needs a trim.
    if !text.contains('<') {
        return text.trim().to_owned();
    }
    let mut result = strip_internal_tags(text);
    result = strip_standalone_pipe_tokens(&result);
    result = strip_trailing_stop_tokens(&result);
    result = strip_reasoning_patterns(&result);
    result.trim().to_string()
}

/// Strip all known internal XML tags and their content.
fn strip_internal_tags(text: &str) -> String {
    let mut result = text.to_string();
    for tag in INTERNAL_TAGS {
        result = strip_xml_tag(&result, tag);
        result = strip_pipe_tag(&result, tag);
    }
    result
}

/// Strip `<tag ...>content</tag>` pairs, handling optional attributes.
///
/// Matches opening tags with or without attributes (e.g. `<thinking>`,
/// `<thinking type="deep">`), and removes everything up to and including
/// the corresponding closing tag.
fn strip_xml_tag(text: &str, tag: &str) -> String {
    let mut result = String::with_capacity(text.len());
    let mut rest = text;

    let open_exact = format!("<{tag}>");
    let open_with_space = format!("<{tag} ");
    let close = format!("</{tag}>");

    loop {
        // Find the earliest opening tag variant.
        let exact_pos = rest.find(&open_exact);
        let space_pos = rest.find(&open_with_space);

        let start = match (exact_pos, space_pos) {
            (Some(a), Some(b)) => Some(a.min(b)),
            (Some(a), None) => Some(a),
            (None, Some(b)) => Some(b),
            (None, None) => None,
        };

        let Some(start) = start else {
            result.push_str(rest);
            break;
        };

        // Push everything before the tag.
        result.push_str(&rest[..start]);

        // Find the end of the opening tag (the `>`).
        let after_open = &rest[start..];
        let Some(gt_pos) = after_open.find('>') else {
            // Malformed tag — keep everything as-is.
            result.push_str(&rest[start..]);
            break;
        };

        // Now look for the closing tag.
        let after_open_tag = &rest[start + gt_pos + 1..];
        if let Some(close_pos) = after_open_tag.find(&close) {
            // Skip past the closing tag.
            rest = &after_open_tag[close_pos + close.len()..];
        } else {
            // No closing tag — strip everything from open tag to end
            // (the tag is likely wrapping remaining content).
            break;
        }
    }
    result
}

/// Strip `<|tag|>...<|/tag|>` pairs (pipe-delimited variant).
fn strip_pipe_tag(text: &str, tag: &str) -> String {
    let mut result = String::with_capacity(text.len());
    let mut rest = text;

    let open = format!("<|{tag}|>");
    let close = format!("<|/{tag}|>");

    loop {
        let Some(start) = rest.find(&open) else {
            result.push_str(rest);
            break;
        };

        result.push_str(&rest[..start]);

        let after_open = &rest[start + open.len()..];
        if let Some(close_pos) = after_open.find(&close) {
            rest = &after_open[close_pos + close.len()..];
        } else {
            // No closing tag — strip to end.
            break;
        }
    }
    result
}

/// Strip standalone pipe tokens (`<|eot_id|>`, `<|im_end|>`, etc.).
fn strip_standalone_pipe_tokens(text: &str) -> String {
    let mut result = text.to_string();
    for token in STANDALONE_PIPE_TOKENS {
        // Simple replacement — these tokens are always standalone.
        result = result.replace(token, "");
    }
    result
}

/// Strip trailing `<|...|>` stop tokens leaked by models as content.
///
/// Some models (e.g. Jamba via OpenRouter) emit their stop/separator token
/// (like `<|eom|>`) as a content delta right before `finish_reason: "stop"`.
/// Because leaked stop tokens are always the last content before the stream
/// ends, we only strip from the trailing position — mid-text occurrences
/// (e.g. a model explaining tokenizers) are preserved.
fn strip_trailing_stop_tokens(text: &str) -> String {
    let mut result = text.to_string();
    loop {
        let trimmed = result.trim_end();
        if let Some(start) = trimmed.rfind("<|") {
            let candidate = &trimmed[start..];
            if let Some(close) = candidate.find("|>")
                && close >= 2
            {
                let token_content = &candidate[2..close];
                // Only strip if the `<|...|>` is at the very end and looks
                // like a control token (alphanumeric + underscore).
                if close + 2 == candidate.len()
                    && !token_content.is_empty()
                    && token_content
                        .chars()
                        .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
                {
                    result = trimmed[..start].to_string();
                    continue; // Check for stacked trailing tokens.
                }
            }
        }
        break;
    }
    result
}

/// Strip reasoning pattern blocks: `<Thinking>...</Thinking>` and similar
/// capitalized variants that some models produce at the start of responses.
fn strip_reasoning_patterns(text: &str) -> String {
    let mut result = text.to_string();
    // Handle capitalized variants not covered by the lowercase tag list.
    for tag in &["Thinking", "Reflection", "Reasoning", "Analysis"] {
        result = strip_xml_tag(&result, tag);
    }
    result
}

/// Attempt to recover structured `ToolCall` from `<function_call>` or
/// `<tool_call>` XML blocks embedded in the response text.
///
/// Returns the cleaned text (with recovered blocks removed) and any
/// recovered tool calls.
pub fn recover_tool_calls_from_content(text: &str) -> (String, Vec<ToolCall>) {
    let mut cleaned = text.to_string();
    let mut tool_calls = Vec::new();

    for tag in TOOL_CALL_TAGS {
        let open_exact = format!("<{tag}>");
        let open_with_space = format!("<{tag} ");
        let close = format!("</{tag}>");

        loop {
            let exact_pos = cleaned.find(&open_exact);
            let space_pos = cleaned.find(&open_with_space);

            let start = match (exact_pos, space_pos) {
                (Some(a), Some(b)) => Some(a.min(b)),
                (Some(a), None) => Some(a),
                (None, Some(b)) => Some(b),
                (None, None) => None,
            };

            let Some(start) = start else {
                break;
            };

            let after_open = &cleaned[start..];
            let Some(gt_pos) = after_open.find('>') else {
                break;
            };

            let content_start = start + gt_pos + 1;
            let after_content = &cleaned[content_start..];

            let Some(close_pos) = after_content.find(&close) else {
                break;
            };

            let xml_content = &cleaned[content_start..content_start + close_pos].trim();

            // Try to parse the content as JSON to extract tool call info.
            if let Some(tc) = parse_tool_call_json(xml_content) {
                tool_calls.push(tc);
            }

            // Remove the entire block from cleaned text.
            let end = content_start + close_pos + close.len();
            cleaned = format!("{}{}", &cleaned[..start], &cleaned[end..]);
        }
    }

    (cleaned.trim().to_string(), tool_calls)
}

/// Parse JSON content from an XML tool call block into a `ToolCall`.
///
/// Accepts formats like:
/// ```json
/// {"name": "exec", "arguments": {"command": "ls"}}
/// ```
/// or:
/// ```json
/// {"tool": "exec", "arguments": {"command": "ls"}}
/// ```
fn parse_tool_call_json(content: &str) -> Option<ToolCall> {
    let parsed: serde_json::Value = serde_json::from_str(content).ok()?;
    let name = parsed
        .get("name")
        .or_else(|| parsed.get("tool"))
        .and_then(|v| v.as_str())?
        .to_string();
    let arguments = parsed
        .get("arguments")
        .or_else(|| parsed.get("parameters"))
        .cloned()
        .unwrap_or(serde_json::json!({}));
    let id = crate::tool_parsing::new_synthetic_tool_call_id("xml");
    Some(ToolCall {
        id,
        name,
        arguments,
        argument_diagnostic: None,
        metadata: None,
    })
}

#[allow(clippy::unwrap_used, clippy::expect_used)]
#[cfg(test)]
mod tests;
