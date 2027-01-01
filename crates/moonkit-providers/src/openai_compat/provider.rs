//! Shared helpers for OpenAI-compatible streaming with tools.
//!
//! This module provides reusable functions for parsing OpenAI-style SSE streams
//! that include tool calls. Used by openai.rs, github_copilot.rs, and kimi_code.rs.

use {
    moonkit_llm::{
        ChatMessage, InputTokenAccounting, ToolCall, Usage, UserContent,
        decode_tool_call_arguments_with_diagnostic, extract_tool_call_metadata,
    },
    serde::Serialize,
};

use super::{
    schema_normalization::{
        collapse_schema_unions_for_non_strict_tools, sanitize_schema_for_openai_compat,
    },
    strict_mode::patch_schema_for_strict_mode,
};

// ============================================================================
// OpenAI Tool Schema Types
// ============================================================================
// These types enforce the correct structure for OpenAI-compatible APIs.
// Using typed structs instead of manual JSON prevents missing fields at compile time.
//
// References:
// - Chat Completions: https://platform.openai.com/docs/guides/function-calling
// - Responses API: https://learn.microsoft.com/en-us/azure/ai-foundry/openai/how-to/responses
// ============================================================================

/// Chat Completions API tool format (nested under "function").
///
/// ```json
/// { "type": "function", "function": { "name": "...", ... } }
/// ```
#[derive(Debug, Serialize)]
pub struct ChatCompletionsTool {
    #[serde(rename = "type")]
    pub tool_type: &'static str,
    pub function: ChatCompletionsFunction,
}

/// The function definition nested inside ChatCompletionsTool.
#[derive(Debug, Serialize)]
pub struct ChatCompletionsFunction {
    pub name: String,
    pub description: String,
    pub parameters: serde_json::Value,
    pub strict: bool,
}

/// Responses API tool format (flat, name at top level).
///
/// ```json
/// { "type": "function", "name": "...", "parameters": {...}, "strict": true }
/// ```
#[derive(Debug, Serialize)]
pub struct ResponsesApiTool {
    #[serde(rename = "type")]
    pub tool_type: &'static str,
    pub name: String,
    pub description: String,
    pub parameters: serde_json::Value,
    pub strict: bool,
}

fn tool_parameters(tool: &serde_json::Value, strict: bool) -> serde_json::Value {
    let mut parameters = tool["parameters"].clone();
    sanitize_schema_for_openai_compat(&mut parameters);
    if strict {
        patch_schema_for_strict_mode(&mut parameters);
    } else {
        collapse_schema_unions_for_non_strict_tools(&mut parameters);
    }
    parameters
}

/// Convert tool schemas to OpenAI Chat Completions function-calling format.
///
/// Uses the nested `function` object format required by Chat Completions API:
/// ```json
/// { "type": "function", "function": { "name": "...", ... } }
/// ```
///
/// When `strict` is `true`, patches schemas for strict mode compliance:
/// - `additionalProperties: false` on all object schemas
/// - All properties included in `required` array
/// - Originally-optional properties made nullable via array-form types
///
/// When `strict` is `false`, schemas are sanitized but not patched for strict
/// mode. This avoids array-form types like `["boolean", "null"]` that
/// non-OpenAI backends (e.g. Google via OpenRouter) reject.
///
/// See: <https://platform.openai.com/docs/guides/function-calling>
pub fn to_openai_tools(tools: &[serde_json::Value], strict: bool) -> Vec<serde_json::Value> {
    let result: Vec<serde_json::Value> = tools
        .iter()
        .filter_map(|t| {
            let name = t["name"].as_str()?.to_string();
            let description = t["description"].as_str().unwrap_or("").to_string();

            // Use typed struct to ensure all required fields are present
            let tool = ChatCompletionsTool {
                tool_type: "function",
                function: ChatCompletionsFunction {
                    name,
                    description,
                    parameters: tool_parameters(t, strict),
                    strict,
                },
            };

            // Serialize to Value for compatibility with existing API
            serde_json::to_value(tool).ok()
        })
        .collect();
    result
}

/// Convert tool schemas to OpenAI Responses API function-calling format.
///
/// Uses the flat format required by the Responses API where `name` is at top level:
/// ```json
/// { "type": "function", "name": "...", "parameters": {...}, "strict": true }
/// ```
///
/// This is the format used by OpenAI Codex and the Responses API.
///
/// When strict mode is enabled, patch schemas for compliance:
/// - `additionalProperties: false` on all object schemas
/// - All properties included in `required` array
///
/// See: <https://learn.microsoft.com/en-us/azure/ai-foundry/openai/how-to/responses>
pub fn to_responses_api_tools(tools: &[serde_json::Value], strict: bool) -> Vec<serde_json::Value> {
    let mut result: Vec<serde_json::Value> = tools
        .iter()
        .filter_map(|t| {
            let name = t["name"].as_str()?.to_string();
            let description = t["description"].as_str().unwrap_or("").to_string();

            // Use typed struct to ensure all required fields are present
            let tool = ResponsesApiTool {
                tool_type: "function",
                name,
                description,
                parameters: tool_parameters(t, strict),
                strict,
            };

            // Serialize to Value for compatibility with existing API
            serde_json::to_value(tool).ok()
        })
        .collect();

    // Sort deterministically by tool name so the serialized tool prefix stays
    // byte-identical across turns for prompt caching.
    result.sort_by(|left, right| {
        let left_name = left
            .get("name")
            .and_then(serde_json::Value::as_str)
            .unwrap_or("");
        let right_name = right
            .get("name")
            .and_then(serde_json::Value::as_str)
            .unwrap_or("");
        left_name.cmp(right_name)
    });
    result
}

/// Convert typed chat messages to Responses API input items.
///
/// Responses API accepts a heterogeneous input array (messages, tool calls, and
/// tool outputs). This keeps one canonical conversion for providers that use
/// Responses transport (SSE or WebSocket).
#[must_use]
pub fn to_responses_input(messages: &[ChatMessage]) -> Vec<serde_json::Value> {
    messages
        .iter()
        .flat_map(|msg| match msg {
            ChatMessage::System { .. } => {
                // System messages are extracted into `instructions`.
                vec![]
            },
            ChatMessage::User { content, .. } => {
                let content_blocks = match content {
                    UserContent::Text(t) => {
                        vec![serde_json::json!({"type": "input_text", "text": t})]
                    },
                    UserContent::Multimodal(parts) => parts
                        .iter()
                        .map(|p| match p {
                            moonkit_llm::ContentPart::Text(t) => {
                                serde_json::json!({"type": "input_text", "text": t})
                            },
                            moonkit_llm::ContentPart::Image { media_type, data } => {
                                let data_uri = format!("data:{media_type};base64,{data}");
                                serde_json::json!({
                                    "type": "input_image",
                                    "image_url": data_uri,
                                })
                            },
                        })
                        .collect(),
                };
                let mut user = serde_json::json!({"role":"user"});
                user["content"] = serde_json::Value::Array(content_blocks);
                vec![user]
            },
            ChatMessage::Assistant {
                content,
                tool_calls,
                ..
            } => {
                if !tool_calls.is_empty() {
                    let mut items: Vec<serde_json::Value> = tool_calls
                        .iter()
                        .flat_map(|tc| {
                            let mut items =
                                crate::http::replay::blocks(crate::http::Protocol::Responses, tc);
                            items.push(serde_json::json!({
                                "type": "function_call",
                                "call_id": tc.id,
                                "name": tc.name,
                                "arguments": tc.arguments.to_string(),
                            }));
                            items
                        })
                        .collect();
                    if let Some(text) = content
                        && !text.is_empty()
                    {
                        items.insert(
                            0,
                            serde_json::json!({
                                "type": "message",
                                "role": "assistant",
                                "content": [{"type": "output_text", "text": text}]
                            }),
                        );
                    }
                    items
                } else {
                    let text = content.as_deref().unwrap_or("");
                    vec![serde_json::json!({
                        "type": "message",
                        "role": "assistant",
                        "content": [{"type": "output_text", "text": text}]
                    })]
                }
            },
            ChatMessage::Tool {
                tool_call_id,
                content,
            } => {
                vec![serde_json::json!({
                    "type": "function_call_output",
                    "call_id": tool_call_id,
                    "output": content,
                })]
            },
        })
        .collect()
}

// Do not silently select one provider signature when aliases disagree.
// The same check protects both JSON completions and incremental Chat calls.
pub(super) fn valid_signature(call: &serde_json::Value) -> bool {
    let mut signature = None;
    for value in [
        &call["thought_signature"],
        &call["metadata"]["thought_signature"],
        &call["extra_content"]["google"]["thought_signature"],
    ] {
        if value.is_null() {
            continue;
        }
        let Some(text) = value.as_str().filter(|s| !s.is_empty()) else {
            return false;
        };
        if signature.replace(text).is_some_and(|prev| prev != text) {
            return false;
        }
    }
    true
}

/// Parse tool_calls from an OpenAI response message (non-streaming).
pub fn parse_tool_calls(message: &serde_json::Value) -> Vec<ToolCall> {
    message["tool_calls"]
        .as_array()
        .map(|tcs| {
            tcs.iter()
                .filter_map(|tc| {
                    if !valid_signature(tc) {
                        return None;
                    }
                    let id = tc["id"].as_str()?.to_string();
                    let name = tc["function"]["name"].as_str()?.to_string();
                    let decoded =
                        decode_tool_call_arguments_with_diagnostic(tc["function"].get("arguments"));
                    let metadata = extract_tool_call_metadata(tc);
                    Some(ToolCall {
                        id,
                        name,
                        arguments: decoded.arguments,
                        argument_diagnostic: decoded.diagnostic,
                        metadata,
                    })
                })
                .collect()
        })
        .unwrap_or_default()
}

fn is_null_sentinel(value: &serde_json::Value) -> bool {
    value.as_str().is_some_and(|raw| {
        let normalized = raw.trim().to_ascii_lowercase();
        matches!(normalized.as_str(), "none" | "null")
    })
}

fn schema_type_includes_null(schema: &serde_json::Value) -> bool {
    match schema.get("type") {
        Some(serde_json::Value::String(kind)) => kind == "null",
        Some(serde_json::Value::Array(kinds)) => {
            kinds.iter().any(|kind| kind.as_str() == Some("null"))
        },
        _ => false,
    }
}

fn schema_type_is_only_null(schema: &serde_json::Value) -> bool {
    match schema.get("type") {
        Some(serde_json::Value::String(kind)) => kind == "null",
        Some(serde_json::Value::Array(kinds)) => {
            !kinds.is_empty() && kinds.iter().all(|kind| kind.as_str() == Some("null"))
        },
        _ => false,
    }
}

fn schema_type_includes_array(schema: &serde_json::Value) -> bool {
    match schema.get("type") {
        Some(serde_json::Value::String(kind)) => kind == "array",
        Some(serde_json::Value::Array(kinds)) => {
            kinds.iter().any(|kind| kind.as_str() == Some("array"))
        },
        _ => false,
    }
}

fn schema_enum_includes(schema: &serde_json::Value, expected: &serde_json::Value) -> bool {
    schema
        .get("enum")
        .and_then(serde_json::Value::as_array)
        .is_some_and(|values| values.iter().any(|value| value == expected))
}

fn schema_allows_null(
    schema: &serde_json::Value,
    parent_required: Option<&[serde_json::Value]>,
    property_name: Option<&str>,
) -> bool {
    if schema_type_includes_null(schema) || schema_enum_includes(schema, &serde_json::Value::Null) {
        return true;
    }

    let is_optional = property_name.is_some_and(|name| {
        !parent_required.is_some_and(|required| {
            required
                .iter()
                .any(|entry| entry.as_str().is_some_and(|entry| entry == name))
        })
    });

    // Strict-mode providers make originally-optional enum fields nullable.
    // Some compatible backends return host-language sentinels like "None"
    // instead of JSON null; only coerce when the schema does not explicitly
    // allow that sentinel as an enum value.
    is_optional
        && schema
            .get("enum")
            .and_then(serde_json::Value::as_array)
            .is_some()
        && !schema_enum_includes(schema, &serde_json::Value::String("None".to_string()))
        && !schema_enum_includes(schema, &serde_json::Value::String("null".to_string()))
}

fn normalize_argument_value(
    value: &mut serde_json::Value,
    schema: &serde_json::Value,
    parent_required: Option<&[serde_json::Value]>,
    property_name: Option<&str>,
) {
    if value.as_str() == Some("") && schema_type_is_only_null(schema) {
        *value = serde_json::Value::Null;
        return;
    }

    if is_null_sentinel(value) && schema_allows_null(schema, parent_required, property_name) {
        *value = serde_json::Value::Null;
        return;
    }

    if schema_type_includes_array(schema)
        && let Some(raw) = value.as_str()
        && raw.trim_start().starts_with('[')
        && let Ok(parsed @ serde_json::Value::Array(_)) = serde_json::from_str(raw)
    {
        *value = parsed;
    }

    match value {
        serde_json::Value::Object(args) => {
            let required = schema
                .get("required")
                .and_then(serde_json::Value::as_array)
                .map(Vec::as_slice);
            let Some(properties) = schema
                .get("properties")
                .and_then(serde_json::Value::as_object)
            else {
                return;
            };

            for (name, nested_value) in args {
                if let Some(nested_schema) = properties.get(name) {
                    normalize_argument_value(nested_value, nested_schema, required, Some(name));
                }
            }
        },
        serde_json::Value::Array(values) => {
            if let Some(items) = schema.get("items") {
                for nested_value in values {
                    normalize_argument_value(nested_value, items, None, None);
                }
            }
        },
        serde_json::Value::Null
        | serde_json::Value::Bool(_)
        | serde_json::Value::Number(_)
        | serde_json::Value::String(_) => {},
    }
}

/// Normalize provider-specific null sentinels in tool-call arguments.
///
/// Some OpenAI-compatible providers translate JSON Schema nullability through a
/// host-language sentinel and return strings like `"None"` for nullable enum
/// fields. The schema still tells us those fields were intended to be JSON null,
/// so repair them at the provider boundary before tool execution.
pub fn normalize_tool_call_arguments_from_schemas(
    tool_calls: &mut [ToolCall],
    tools: &[serde_json::Value],
) {
    for tool_call in tool_calls {
        let Some(tool) = tools.iter().find(|tool| {
            tool.get("name")
                .and_then(serde_json::Value::as_str)
                .is_some_and(|name| name == tool_call.name)
        }) else {
            continue;
        };
        let Some(parameters) = tool.get("parameters") else {
            continue;
        };
        normalize_argument_value(&mut tool_call.arguments, parameters, None, None);
    }
}

fn usage_value_at_path(usage: &serde_json::Value, path: &[&str]) -> Option<u64> {
    let mut cursor = usage;
    for key in path {
        cursor = cursor.get(*key)?;
    }
    cursor
        .as_u64()
        .or_else(|| cursor.as_str().and_then(|raw| raw.parse::<u64>().ok()))
}

fn usage_field_u32(usage: &serde_json::Value, paths: &[&[&str]]) -> Option<u32> {
    paths
        .iter()
        .find_map(|path| usage_value_at_path(usage, path))
        .map(|n| n.min(u32::MAX as u64) as u32)
}

fn usage_object_from_payload(payload: &serde_json::Value) -> Option<&serde_json::Value> {
    if let Some(usage) = payload.get("usage").filter(|usage| usage.is_object()) {
        return Some(usage);
    }

    if let Some(usage) = payload
        .get("choices")
        .and_then(serde_json::Value::as_array)
        .and_then(|choices| choices.first())
        .and_then(|choice| choice.get("usage"))
        .filter(|usage| usage.is_object())
    {
        return Some(usage);
    }

    if let Some(usage) = payload
        .get("choices")
        .and_then(serde_json::Value::as_array)
        .and_then(|choices| choices.first())
        .and_then(|choice| choice.get("delta"))
        .and_then(|delta| delta.get("usage"))
        .filter(|usage| usage.is_object())
    {
        return Some(usage);
    }

    if let Some(usage) = payload
        .get("choices")
        .and_then(serde_json::Value::as_array)
        .and_then(|choices| choices.first())
        .and_then(|choice| choice.get("message"))
        .and_then(|message| message.get("usage"))
        .filter(|usage| usage.is_object())
    {
        return Some(usage);
    }

    payload
        .get("x_groq")
        .and_then(|x_groq| x_groq.get("usage"))
        .filter(|usage| usage.is_object())
}

/// Parse usage payloads from OpenAI-compatible backends.
///
/// Different providers use different field names:
/// - OpenAI-style: `prompt_tokens`, `completion_tokens`
/// - Anthropic/MiniMax-style: `input_tokens`, `output_tokens`
/// - Cache fields may be top-level or nested in `*_tokens_details`.
#[must_use]
pub fn parse_openai_compat_usage(usage: &serde_json::Value) -> Usage {
    let mut snapshot = UsageSnapshot::default();
    snapshot.merge(usage);
    snapshot.finish()
}

/// Parse usage from an OpenAI-compatible payload, checking common nesting variants.
///
/// Providers differ on where they place usage metadata:
/// - top-level `usage`
/// - `choices[0].usage`
/// - `choices[0].delta.usage`
/// - `choices[0].message.usage`
/// - provider extension blocks (for example `x_groq.usage`)
#[must_use]
pub fn parse_openai_compat_usage_from_payload(payload: &serde_json::Value) -> Option<Usage> {
    usage_object_from_payload(payload).map(parse_openai_compat_usage)
}

/// Providers can send the prompt, cache details and output counters in
/// separate cumulative snapshots. Normalize inclusive totals only once.
#[derive(Default)]
pub(crate) struct UsageSnapshot {
    prompt: Option<u32>,
    input: u32,
    output: u32,
    cached: Option<u32>,
    missed: Option<u32>,
    read: u32,
    written: Option<u32>,
    included_write: Option<u32>,
    ephemeral_5m: u32,
    ephemeral_1h: u32,
}

impl UsageSnapshot {
    pub(crate) fn update(&mut self, payload: &serde_json::Value) {
        if let Some(usage) = usage_object_from_payload(payload) {
            self.merge(usage);
        }
    }

    fn merge(&mut self, usage: &serde_json::Value) {
        let field = |paths: &[&[&str]]| usage_field_u32(usage, paths);
        self.prompt = field(&[&["prompt_tokens"], &["promptTokens"]]).or(self.prompt);
        self.input = field(&[&["input_tokens"], &["inputTokens"]]).unwrap_or(self.input);
        self.output = field(&[
            &["completion_tokens"],
            &["completionTokens"],
            &["output_tokens"],
            &["outputTokens"],
        ])
        .unwrap_or(self.output);
        self.cached = field(&[
            &["prompt_tokens_details", "cached_tokens"],
            &["promptTokensDetails", "cachedTokens"],
            &["input_tokens_details", "cached_tokens"],
            &["inputTokensDetails", "cachedTokens"],
            &["prompt_cache_hit_tokens"],
        ])
        .or(self.cached);
        self.missed = field(&[&["prompt_cache_miss_tokens"]]).or(self.missed);
        self.read = field(&[
            &["cache_read_input_tokens"],
            &["cacheReadInputTokens"],
            &["input_tokens_details", "cache_read_input_tokens"],
            &["inputTokensDetails", "cacheReadInputTokens"],
        ])
        .unwrap_or(self.read);
        self.written = field(&[
            &["cache_creation_input_tokens"],
            &["cacheCreationInputTokens"],
            &["input_tokens_details", "cache_creation_input_tokens"],
            &["inputTokensDetails", "cacheCreationInputTokens"],
        ])
        .or(self.written);
        self.included_write = field(&[
            &["prompt_tokens_details", "cache_creation_tokens"],
            &["prompt_tokens_details", "cache_write_tokens"],
            &["input_tokens_details", "cache_creation_tokens"],
            &["input_tokens_details", "cache_write_tokens"],
            &["promptTokensDetails", "cacheCreationTokens"],
            &["promptTokensDetails", "cacheWriteTokens"],
            &["inputTokensDetails", "cacheCreationTokens"],
            &["inputTokensDetails", "cacheWriteTokens"],
        ])
        .or(self.included_write);
        self.ephemeral_5m =
            field(&[&["cache_creation", "ephemeral_5m_input_tokens"]]).unwrap_or(self.ephemeral_5m);
        self.ephemeral_1h =
            field(&[&["cache_creation", "ephemeral_1h_input_tokens"]]).unwrap_or(self.ephemeral_1h);
    }

    pub(crate) fn finish(&self) -> Usage {
        // OpenAI includes cached tokens in the prompt. Anthropic reports
        // fresh input and cache buckets separately, including in later deltas.
        let prompt = self.prompt.filter(|count| *count > 0);
        let accounting =
            if prompt.is_some() || self.cached.is_some() || self.included_write.is_some() {
                InputTokenAccounting::Inclusive
            } else {
                InputTokenAccounting::Exclusive
            };
        self.finish_with(accounting)
    }

    pub(crate) fn finish_with(&self, accounting: InputTokenAccounting) -> Usage {
        let total = self.prompt.filter(|count| *count > 0).unwrap_or(self.input);
        // DeepSeek may report cache hits and misses separately. A prompt
        // total, when present, already includes both.
        let (accounting, total) = match (total, self.missed) {
            (0, Some(fresh)) => (InputTokenAccounting::Exclusive, fresh),
            _ => (accounting, total),
        };
        Usage::from_input_tokens(
            accounting,
            total,
            self.output,
            self.cached.unwrap_or(self.read),
            // TTL buckets break down the same Anthropic aggregate.
            self.written
                .or(self.included_write)
                .unwrap_or_else(|| self.ephemeral_5m.saturating_add(self.ephemeral_1h)),
        )
    }
}
