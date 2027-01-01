use {
    super::provider::{parse_openai_compat_usage, to_responses_input},
    moonkit_llm::{
        ChatMessage, CompletionResponse, Error, StreamEvent, ToolCall,
        decode_tool_call_arguments_with_diagnostic, extract_tool_call_metadata,
    },
    std::collections::BTreeMap,
};
/// Strip reasoning tags from content, returning `(visible, thinking)`.
///
/// Models like DeepSeek R1, QwQ, and MiniMax embed chain-of-thought reasoning
/// inside tags like `<think>` or `<thought>` in the `content` field rather than using a separate
/// `reasoning_content` field.  This helper splits content into the visible
/// answer text and the thinking text so callers can handle them appropriately.
///
/// Edge cases handled:
/// - Multiple reasoning blocks interspersed with answer text
/// - Unclosed reasoning tag (remainder treated as reasoning)
/// - Empty reasoning blocks
/// - Nested angle brackets inside thinking text
pub fn strip_think_tags(content: &str) -> (String, String) {
    let mut visible = String::new();
    let mut thinking = String::new();
    let mut remaining = content;

    loop {
        match find_next_open_tag(remaining) {
            Some((start, tag)) => {
                // Text before <think> is visible
                visible.push_str(&remaining[..start]);
                let after_open = &remaining[start + tag.open().len()..];
                match after_open.find(tag.close()) {
                    Some(end) => {
                        thinking.push_str(&after_open[..end]);
                        remaining = &after_open[end + tag.close().len()..];
                    },
                    None => {
                        // Unclosed reasoning tag — treat rest as reasoning
                        thinking.push_str(after_open);
                        break;
                    },
                }
            },
            None => {
                visible.push_str(remaining);
                break;
            },
        }
    }

    (
        visible.trim_start().to_string(),
        thinking.trim_start().to_string(),
    )
}

#[derive(Clone, Copy)]
enum ReasoningTag {
    Think,
    Thought,
}

impl ReasoningTag {
    const ALL: [Self; 2] = [Self::Think, Self::Thought];

    fn open(self) -> &'static str {
        match self {
            Self::Think => "<think>",
            Self::Thought => "<thought>",
        }
    }

    fn close(self) -> &'static str {
        match self {
            Self::Think => "</think>",
            Self::Thought => "</thought>",
        }
    }
}

fn find_next_open_tag(text: &str) -> Option<(usize, ReasoningTag)> {
    // Search only to the next tag, even in a long run of one tag type.
    text.match_indices('<').find_map(|(pos, _)| {
        ReasoningTag::ALL
            .into_iter()
            .find(|tag| text[pos..].starts_with(tag.open()))
            .map(|tag| (pos, tag))
    })
}

fn longest_reasoning_open_tag_suffix(text: &str) -> usize {
    ReasoningTag::ALL
        .into_iter()
        .map(|tag| longest_tag_suffix(text, tag.open()))
        .max()
        .unwrap_or_default()
}

struct StartedCall {
    id: String,
    name: String,
    signature: Option<String>,
}

/// State for tracking streaming tool calls.
#[derive(Default)]
pub struct StreamingToolState {
    /// Sparse call indices in deterministic completion order.
    tool_calls: BTreeMap<usize, StartedCall>,
    explicit_reasoning: bool,
    usage: super::provider::UsageSnapshot,
    /// Which reasoning tag opened the current block.
    current_reasoning_tag: Option<ReasoningTag>,
    /// Whether we are still stripping leading whitespace at the start of a
    /// reasoning block. Set to `true` when entering a reasoning tag, cleared once
    /// non-whitespace reasoning content is emitted.
    think_strip_leading_ws: bool,
    /// Whether we are still stripping leading whitespace from visible content
    /// after exiting a reasoning tag block. Models often emit `\n\n` between
    /// reasoning and the actual answer.
    visible_strip_leading_ws: bool,
    /// Buffer for detecting reasoning tags that may be split
    /// across SSE chunk boundaries.
    tag_buffer: String,
}

/// Result of processing a single SSE line.
#[derive(Debug)]
pub enum SseLineResult {
    /// No actionable event (empty line, non-data prefix)
    Skip,
    /// Stream is done
    Done,
    /// Events to yield
    Events(Vec<StreamEvent>),
}

/// Emit a `ReasoningDelta`, stripping leading whitespace at the start of a
/// think block so the UI doesn't show a blank prefix.
fn emit_reasoning(text: String, strip_leading_ws: &mut bool, events: &mut Vec<StreamEvent>) {
    if text.is_empty() {
        return;
    }
    let emitted = if *strip_leading_ws {
        let trimmed = text.trim_start();
        if trimmed.is_empty() {
            // Entire chunk was whitespace — keep stripping
            return;
        }
        *strip_leading_ws = false;
        trimmed.to_string()
    } else {
        text
    };
    events.push(StreamEvent::ReasoningDelta(emitted));
}

/// Emit a visible `Delta`, stripping leading whitespace after a `</think>`
/// block so the UI doesn't show blank lines before the answer.
fn emit_visible(text: String, strip_leading_ws: &mut bool, events: &mut Vec<StreamEvent>) {
    if text.is_empty() {
        return;
    }
    let emitted = if *strip_leading_ws {
        let trimmed = text.trim_start();
        if trimmed.is_empty() {
            // Entire chunk was whitespace — keep stripping
            return;
        }
        *strip_leading_ws = false;
        trimmed.to_string()
    } else {
        text
    };
    events.push(StreamEvent::Delta(emitted));
}

/// Process streamed content through the reasoning-tag state machine.
///
/// Content arriving inside `<think>...</think>` or `<thought>...</thought>` is emitted as
/// `ReasoningDelta`; content outside is emitted as `Delta`.
/// Tags may be split across SSE chunks — `tag_buffer` accumulates
/// partial tag fragments until they can be resolved.
/// Leading whitespace at the start of each reasoning block is stripped.
fn process_content_think_tags(
    content: &str,
    state: &mut StreamingToolState,
    events: &mut Vec<StreamEvent>,
) {
    // Walk a borrowed tail. Copying the entire remaining string for every
    // open and close made alternating reasoning and text quadratic.
    let mut prefix = std::mem::take(&mut state.tag_buffer);
    let mut rest = if prefix.is_empty() {
        content
    } else {
        prefix.push_str(content);
        &prefix
    };
    loop {
        if let Some(tag) = state.current_reasoning_tag {
            if let Some((before, after)) = rest.split_once(tag.close()) {
                emit_reasoning(before.into(), &mut state.think_strip_leading_ws, events);
                state.current_reasoning_tag = None;
                state.visible_strip_leading_ws = true;
                rest = after;
                continue;
            }
            let suffix = longest_tag_suffix(rest, tag.close());
            let (text, partial) = rest.split_at(rest.len() - suffix);
            emit_reasoning(text.into(), &mut state.think_strip_leading_ws, events);
            state.tag_buffer.push_str(partial);
            return;
        }

        if let Some((pos, tag)) = find_next_open_tag(rest) {
            emit_visible(
                rest[..pos].into(),
                &mut state.visible_strip_leading_ws,
                events,
            );
            state.current_reasoning_tag = Some(tag);
            state.think_strip_leading_ws = true;
            rest = &rest[pos + tag.open().len()..];
            continue;
        }
        let suffix = longest_reasoning_open_tag_suffix(rest);
        let (text, partial) = rest.split_at(rest.len() - suffix);
        emit_visible(text.into(), &mut state.visible_strip_leading_ws, events);
        state.tag_buffer.push_str(partial);
        return;
    }
}

/// Return the length of the longest suffix of `text` that is a prefix of `tag`.
///
/// For example, `longest_tag_suffix("abc<th", "<think>")` returns 3 because
/// `"<th"` is a 3-character prefix of `"<think>"`.
fn longest_tag_suffix(text: &str, tag: &str) -> usize {
    let text_bytes = text.as_bytes();
    let tag_bytes = tag.as_bytes();
    let max_check = text_bytes.len().min(tag_bytes.len());
    for len in (1..=max_check).rev() {
        if text_bytes[text_bytes.len() - len..] == tag_bytes[..len] {
            return len;
        }
    }
    0
}

/// Process a single SSE data line and return any events to yield.
///
/// This handles the common OpenAI streaming format used by:
/// - OpenAI API
/// - GitHub Copilot API
/// - Kimi Code API
/// - Any other OpenAI-compatible API
///
/// Content inside `<think>...</think>` tags is emitted as `ReasoningDelta`
/// events rather than `Delta`, allowing the UI to show reasoning text
/// separately. This handles models (DeepSeek R1, QwQ, MiniMax) that embed
/// chain-of-thought in `content` rather than using `reasoning_content`.
pub fn process_openai_sse_line(data: &str, state: &mut StreamingToolState) -> SseLineResult {
    if data == "[DONE]" {
        return SseLineResult::Done;
    }

    let Ok(evt) = serde_json::from_str::<serde_json::Value>(data) else {
        return SseLineResult::Skip;
    };

    let mut events = Vec::new();
    if evt["type"] == "error" || !evt["error"].is_null() {
        return SseLineResult::Events(vec![StreamEvent::Error(
            crate::http::transport::remote_error(&evt)
                .unwrap_or_else(|| Error::Protocol("chat stream failed".into())),
        )]);
    }

    state.usage.update(&evt);

    let delta = &evt["choices"][0]["delta"];

    let invalid = || {
        SseLineResult::Events(vec![StreamEvent::Error(Error::Protocol(
            "invalid chat delta".into(),
        ))])
    };
    if !evt.is_object()
        || (!evt["choices"].is_null() && !evt["choices"].is_array())
        || (!delta.is_null() && !delta.is_object())
        || (!delta["tool_calls"].is_null() && !delta["tool_calls"].is_array())
        || !delta["function_call"].is_null()
        || ["content", "reasoning_content"]
            .iter()
            .any(|key| !delta[*key].is_null() && !delta[*key].is_string())
    {
        return invalid();
    }

    // Handle user-visible text content, stripping <think> tags.
    if let Some(content) = delta["content"].as_str()
        && !content.is_empty()
    {
        process_content_think_tags(content, state, &mut events);
    }

    // Some OpenAI-compatible backends stream planning text in
    // `reasoning_content` or `reasoning`. Surface it separately so UI can
    //  show it in the thinking area without polluting final assistant text.
    state.explicit_reasoning |= delta["reasoning_content"]
        .as_str()
        .is_some_and(|s| !s.is_empty());
    let reasoning_text = delta["reasoning_content"]
        .as_str()
        .or_else(|| delta["reasoning"].as_str());
    if let Some(reasoning_content) = reasoning_text
        && !reasoning_content.is_empty()
    {
        events.push(StreamEvent::ReasoningDelta(reasoning_content.to_string()));
    }

    // Handle tool calls
    if let Some(tcs) = delta["tool_calls"].as_array() {
        // Some compatible providers send an array of complete calls with
        // no indices. Position is unambiguous only for the opening batch.
        let positional = tcs.len() > 1 && tcs.iter().any(|tc| tc.get("index").is_none());
        if positional
            && (!state.tool_calls.is_empty() || tcs.iter().any(|tc| tc.get("index").is_some()))
        {
            return invalid();
        }
        for (position, tc) in tcs.iter().enumerate() {
            if !tc.is_object()
                || (!tc["function"].is_null() && !tc["function"].is_object())
                || [
                    &tc["id"],
                    &tc["function"]["name"],
                    &tc["function"]["arguments"],
                ]
                .into_iter()
                .any(|v| !v.is_null() && !v.is_string())
                || !super::provider::valid_signature(tc)
            {
                return invalid();
            }
            let index = match tc.get("index") {
                Some(v) => {
                    let Some(index) = v.as_u64().and_then(|n| usize::try_from(n).ok()) else {
                        return invalid();
                    };
                    index
                },
                None if positional || state.tool_calls.is_empty() => position,
                None => match state.tool_calls.first_key_value() {
                    Some((&index, _)) if state.tool_calls.len() == 1 => index,
                    _ => return invalid(),
                },
            };
            let id = tc["id"].as_str();
            let name = tc["function"]["name"].as_str();
            let mut metadata = extract_tool_call_metadata(tc);
            let signature = metadata
                .as_ref()
                .and_then(|meta| meta.get("thought_signature"))
                .and_then(serde_json::Value::as_str);
            if let Some(previous) = state.tool_calls.get(&index) {
                // Some proxies repeat the identity with every argument
                // fragment. A signature cannot be added or revised later.
                if id.is_some_and(|v| v != previous.id)
                    || name.is_some_and(|v| v != previous.name)
                    || signature.is_some_and(|v| Some(v) != previous.signature.as_deref())
                    || (id.is_some()
                        && name.is_some()
                        && tc["function"]["arguments"]
                            .as_str()
                            .is_none_or(str::is_empty))
                {
                    return invalid();
                }
            } else {
                let (Some(id), Some(name)) = (id, name) else {
                    return invalid();
                };
                state.tool_calls.insert(index, StartedCall {
                    id: id.into(),
                    name: name.into(),
                    signature: signature.map(str::to_owned),
                });
                if state.explicit_reasoning {
                    crate::http::replay::mark_reasoning(&mut metadata);
                }
                events.push(StreamEvent::ToolCallStart {
                    id: id.to_string(),
                    name: name.to_string(),
                    index,
                    metadata,
                });
            }

            // Handle arguments delta
            if let Some(args_delta) = tc["function"]["arguments"].as_str()
                && !args_delta.is_empty()
            {
                events.push(StreamEvent::ToolCallArgumentsDelta {
                    index,
                    delta: args_delta.to_string(),
                });
            }
        }
    }

    let reason = &evt["choices"][0]["finish_reason"];
    if !reason.is_null()
        && (!matches!(
            reason.as_str(),
            Some("stop" | "tool_calls" | "function_call")
        ) || (matches!(reason.as_str(), Some("tool_calls" | "function_call"))
            && state.tool_calls.is_empty()))
    {
        events.push(StreamEvent::Error(Error::Protocol(
            "chat completion interrupted".into(),
        )));
    }

    SseLineResult::Events(events)
}

/// Generate the final events when stream ends (tool call completions + done).
///
/// Any residual content in the think-tag buffer is flushed as the appropriate
/// event type (reasoning if we were inside a think block, visible otherwise).
pub fn finalize_stream(state: &mut StreamingToolState) -> Vec<StreamEvent> {
    let mut events = Vec::new();

    // Flush any remaining think-tag buffer content
    if !state.tag_buffer.is_empty() {
        let remaining = std::mem::take(&mut state.tag_buffer);
        if state.current_reasoning_tag.is_some() {
            events.push(StreamEvent::ReasoningDelta(remaining));
        } else {
            events.push(StreamEvent::Delta(remaining));
        }
    }

    // Emit completion for any pending tool calls
    for index in state.tool_calls.keys() {
        events.push(StreamEvent::ToolCallComplete { index: *index });
    }

    events.push(StreamEvent::Done(state.usage.finish()));
    events
}

// ============================================================================
// Responses API helpers (shared by openai.rs and github_copilot.rs)
// ============================================================================

/// Split system messages into `instructions` and convert the rest to Responses
/// API `input` items.
///
/// The Responses API uses a top-level `instructions` field instead of a system
/// message role.  This function extracts all system messages, joins them with
/// `\n\n`, and converts the remaining messages via [`to_responses_input`].
#[must_use]
pub fn split_responses_instructions_and_input(
    mut messages: Vec<ChatMessage>,
) -> (Option<String>, Vec<serde_json::Value>) {
    let mut instructions: Option<String> = None;
    for message in &mut messages {
        let ChatMessage::System { content } = message else {
            continue;
        };
        if content.trim().is_empty() {
            continue;
        }
        if let Some(joined) = &mut instructions {
            joined.push_str("\n\n");
            joined.push_str(content);
        } else {
            instructions = Some(std::mem::take(content));
        }
    }
    // to_responses_input already skips system messages.
    (instructions, to_responses_input(&messages))
}

/// Model-aware variant of [`split_responses_instructions_and_input`].
///
/// Starting with GPT-6.2, OpenAI Responses API places top-level `instructions`
/// *after* `input` and bills them at the uncached rate on every request. For
/// those models, move the joined system prompt into a leading `developer`
/// message at the start of `input` so the static prefix qualifies for prompt
/// caching.
#[must_use]
pub fn split_responses_instructions_and_input_for_model(
    model_id: &str,
    messages: Vec<ChatMessage>,
) -> (Option<String>, Vec<serde_json::Value>) {
    let (instructions, mut input) = split_responses_instructions_and_input(messages);
    if crate::model_capabilities::prefers_developer_message_for_instructions(model_id)
        && let Some(system_prompt) = instructions
    {
        input.insert(
            0,
            serde_json::json!({
                "role": "developer",
                "content": [{ "type": "input_text", "text": system_prompt }],
            }),
        );
        return (None, input);
    }
    (instructions, input)
}

/// Derive a stable, bounded-length `prompt_cache_key` from a session identifier.
///
/// Uses a SHA-256 lowercase hex digest (64 ASCII chars) so the key is:
/// - deterministic across turns and restarts for the same session,
/// - always within OpenAI's 64-character `prompt_cache_key` limit, and
/// - free of raw internal session keys (channel IDs, usernames, phone numbers).
#[must_use]
pub fn derive_prompt_cache_key(session_key: &str) -> Option<String> {
    use sha2::Digest as _;

    let trimmed = session_key.trim();
    if trimmed.is_empty() {
        return None;
    }
    let digest = sha2::Sha256::digest(trimmed.as_bytes());
    Some(hex_digest(&digest))
}

pub(crate) fn hex_digest(digest: &[u8]) -> String {
    use std::fmt::Write as _;
    let mut out = String::with_capacity(digest.len() * 2);
    for byte in digest {
        let _ = write!(&mut out, "{byte:02x}");
    }
    out
}

/// Resolve the output index from a Responses API event.
///
/// The Responses API uses `output_index` for items and `index` for
/// sub-item fields.  WebSocket events may also use `item_index`.
/// Falls back to `fallback` if none of these keys are present.
pub fn responses_output_index(event: &serde_json::Value, fallback: usize) -> usize {
    event
        .get("output_index")
        .or_else(|| event.get("item_index"))
        .or_else(|| event.get("index"))
        .and_then(serde_json::Value::as_u64)
        .map(|i| i as usize)
        .unwrap_or(fallback)
}

/// Parse a non-streaming Responses API JSON response into [`CompletionResponse`].
///
/// The Responses API returns an `output` array containing `message` items
/// (with `content[].text`) and `function_call` items (with `call_id`, `name`,
/// `arguments`).
pub fn parse_responses_completion(resp: &serde_json::Value) -> CompletionResponse {
    let mut text: Option<String> = None;
    let mut reasoning = String::new();
    let mut tool_calls: Vec<ToolCall> = Vec::new();

    if let Some(output) = resp.get("output").and_then(|o| o.as_array()) {
        for item in output {
            match item["type"].as_str().unwrap_or("") {
                "message" => {
                    if let Some(content) = item.get("content").and_then(|c| c.as_array()) {
                        for part in content {
                            if part["type"].as_str() == Some("output_text")
                                && let Some(t) = part["text"].as_str()
                            {
                                text = Some(text.map_or_else(|| t.to_string(), |prev| prev + t));
                            }
                        }
                    }
                },
                "reasoning" => {
                    if let Some(summary) = item["summary"].as_array() {
                        reasoning.extend(summary.iter().filter_map(|part| part["text"].as_str()));
                    }
                },
                "function_call" => {
                    let id = item["call_id"].as_str().unwrap_or("").to_string();
                    let name = item["name"].as_str().unwrap_or("").to_string();
                    let decoded = decode_tool_call_arguments_with_diagnostic(item.get("arguments"));
                    tool_calls.push(ToolCall {
                        id,
                        name,
                        arguments: decoded.arguments,
                        argument_diagnostic: decoded.diagnostic,
                        metadata: None,
                    });
                },
                _ => {},
            }
        }
    }

    let usage = resp
        .get("usage")
        .map(parse_openai_compat_usage)
        .unwrap_or_default();

    CompletionResponse {
        reasoning: (!reasoning.is_empty()).then_some(reasoning),
        text,
        tool_calls,
        usage,
    }
}
