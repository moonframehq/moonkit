use crate::sanitize_tool_result;

use super::{
    chat::{ChatMessage, ContentPart, UserContent},
    decode_tool_call_arguments_with_diagnostic,
    types::{TOOL_CALL_METADATA_KEYS, ToolCall},
};

/// Extract allowlisted metadata keys from a tool-call JSON object.
///
/// Returns `None` when no metadata keys are present, keeping the common path
/// allocation-free.
#[must_use]
pub fn extract_tool_call_metadata(
    tc: &serde_json::Value,
) -> Option<serde_json::Map<String, serde_json::Value>> {
    let obj = tc.as_object()?;
    let nested = obj.get("metadata").and_then(serde_json::Value::as_object);
    let gemini = obj
        .get("extra_content")
        .and_then(|extra| extra.get("google"))
        .and_then(serde_json::Value::as_object);
    let meta: serde_json::Map<_, _> = TOOL_CALL_METADATA_KEYS
        .iter()
        .filter_map(|&k| {
            [Some(obj), nested, gemini]
                .into_iter()
                .flatten()
                .filter_map(|source| source.get(k))
                .find(|v| !v.is_null())
                .filter(|v| v.as_str().is_some_and(|s| !s.is_empty()))
                .map(|v| (k.to_string(), v.clone()))
        })
        .collect();
    if meta.is_empty() {
        None
    } else {
        Some(meta)
    }
}

fn parse_data_uri(uri: &str) -> Option<(&str, &str)> {
    let rest = uri.strip_prefix("data:")?;
    let (media_type, data) = rest.split_once(";base64,")?;
    if !media_type.starts_with("image/") || data.is_empty() {
        return None;
    }
    Some((media_type, data))
}

/// Host policy for converting persisted history to model input.
#[derive(Default)]
pub struct HistoryOptions<'a> {
    /// Base for relative document references. Without it the original reference is used.
    pub sessions_dir: Option<&'a std::path::Path>,
    /// Sanitize and truncate each tool result at this many bytes, before the marker.
    pub max_tool_result_bytes: Option<usize>,
}

impl HistoryOptions<'_> {
    /// Convert session history, excluding tool results without a matching call.
    #[must_use]
    pub fn convert(&self, values: &[serde_json::Value]) -> Vec<ChatMessage> {
        values_to_chat_messages_inner(values, Some(self))
    }
}

/// Convert persisted JSON messages (from session store) to typed `ChatMessage`s.
///
/// Skips messages that don't have a valid `role` field.
/// Metadata fields (`created_at`, `model`, `provider`, `inputTokens`,
/// `outputTokens`, `channel`) are silently dropped — they only exist in
/// the persisted JSON, not in `ChatMessage`.
#[must_use]
pub fn values_to_chat_messages(values: &[serde_json::Value]) -> Vec<ChatMessage> {
    HistoryOptions::default().convert(values)
}

/// Convert persisted JSON messages (from session store) to typed `ChatMessage`s,
/// sanitizing tool results before they are sent back to an LLM provider.
#[must_use]
pub fn values_to_chat_messages_with_tool_result_limit(
    values: &[serde_json::Value],
    max_tool_result_bytes: usize,
) -> Vec<ChatMessage> {
    HistoryOptions {
        max_tool_result_bytes: Some(max_tool_result_bytes),
        ..Default::default()
    }
    .convert(values)
}

/// Convert provider-format JSON messages to typed `ChatMessage`s without
/// dropping tool results.
///
/// Hook-modified LLM payloads are already provider-bound, so preserve their
/// tool messages exactly instead of applying session-store orphan filtering.
#[must_use]
pub fn provider_values_to_chat_messages(values: &[serde_json::Value]) -> Vec<ChatMessage> {
    values_to_chat_messages_inner(values, None)
}

fn maybe_limit_tool_result_content(
    content: String,
    max_tool_result_bytes: Option<usize>,
) -> String {
    max_tool_result_bytes
        .map(|max_bytes| sanitize_tool_result(&content, max_bytes))
        .unwrap_or(content)
}

fn values_to_chat_messages_inner(
    values: &[serde_json::Value],
    history: Option<&HistoryOptions<'_>>,
) -> Vec<ChatMessage> {
    let max_tool_result_bytes = history.and_then(|options| options.max_tool_result_bytes);
    let sessions_dir = history.and_then(|options| options.sessions_dir);
    let mut messages = Vec::with_capacity(values.len());
    // Track tool_call IDs emitted by assistant messages so we only include
    // tool/tool_result messages that have a matching assistant tool_call.
    // Orphan tool results (e.g. from explicit /sh commands) would cause
    // provider API errors.
    let mut pending_tool_call_ids: std::collections::HashSet<String> =
        std::collections::HashSet::new();
    for val in values {
        let Some(role) = val["role"].as_str() else {
            continue;
        };
        match role {
            "system" => {
                let content = val["content"].as_str().unwrap_or("").to_string();
                messages.push(ChatMessage::system(content));
            },
            "user" => {
                // Extract sender name from persisted channel metadata.
                let sender_name = val
                    .get("channel")
                    .and_then(|ch| {
                        ch["sender_name"]
                            .as_str()
                            .or_else(|| ch["username"].as_str())
                    })
                    .or_else(|| val["name"].as_str())
                    .map(|s| s.to_string());

                let document_context = val["documents"].as_array().and_then(|documents| {
                    let mut sections = Vec::new();
                    for document in documents {
                        let Some(display_name) = document["display_name"].as_str() else {
                            continue;
                        };
                        let Some(mime_type) = document["mime_type"].as_str() else {
                            continue;
                        };
                        let Some(media_ref) = document["media_ref"].as_str() else {
                            continue;
                        };
                        let path = sessions_dir.map(|dir| dir.join(media_ref));
                        let local_path = path.as_deref().map(|p| p.to_string_lossy()).unwrap_or_else(|| media_ref.into());
                        sections.push(format!(
                            "filename: {display_name}\nmime_type: {mime_type}\nlocal_path: {local_path}\nmedia_ref: {media_ref}"
                        ));
                    }
                    if sections.is_empty() {
                        None
                    } else {
                        let mut rendered = vec!["[Inbound documents available]".to_string()];
                        rendered.extend(sections);
                        Some(rendered.join("\n\n"))
                    }
                });

                // Content can be a string or an array (multimodal).
                if let Some(text) = val["content"].as_str() {
                    let content = if let Some(ref document_context) = document_context {
                        if text.trim().is_empty() {
                            document_context.clone()
                        } else {
                            format!("{text}\n\n{document_context}")
                        }
                    } else {
                        text.to_string()
                    };
                    messages.push(ChatMessage::User {
                        content: UserContent::Text(content),
                        name: sender_name,
                    });
                } else if let Some(arr) = val["content"].as_array() {
                    let mut parts: Vec<ContentPart> = arr
                        .iter()
                        .filter_map(|block| {
                            let block_type = block["type"].as_str()?;
                            match block_type {
                                "text" | "input_text" => {
                                    let text = block["text"].as_str()?.to_string();
                                    Some(ContentPart::Text(text))
                                },
                                "image" if block["source"]["type"] == "base64" => {
                                    let source = &block["source"];
                                    let media_type =
                                        source["media_type"].as_str()?.strip_prefix("image/")?;
                                    let data = source["data"].as_str()?;
                                    if media_type.is_empty() || data.is_empty() {
                                        return None;
                                    }
                                    Some(ContentPart::Image {
                                        media_type: format!("image/{media_type}"),
                                        data: data.into(),
                                    })
                                },
                                "image_url" | "input_image" => {
                                    let image = &block["image_url"];
                                    let url = image["url"].as_str().or_else(|| image.as_str())?;
                                    let (media_type, data) = parse_data_uri(url)?;
                                    Some(ContentPart::Image {
                                        media_type: media_type.to_string(),
                                        data: data.to_string(),
                                    })
                                },
                                _ => None,
                            }
                        })
                        .collect();
                    if let Some(document_context) = document_context {
                        if let Some(ContentPart::Text(text)) = parts
                            .iter_mut()
                            .find(|part| matches!(part, ContentPart::Text(_)))
                        {
                            if !text.trim().is_empty() {
                                text.push_str("\n\n");
                            }
                            text.push_str(&document_context);
                        } else {
                            parts.insert(0, ContentPart::Text(document_context));
                        }
                    }
                    messages.push(ChatMessage::User {
                        content: UserContent::Multimodal(parts),
                        name: sender_name,
                    });
                } else {
                    messages.push(ChatMessage::User {
                        content: UserContent::Text(document_context.unwrap_or_default()),
                        name: sender_name,
                    });
                }
            },
            "assistant" => {
                let content = val["content"].as_str().map(|s| s.to_string());
                let reasoning = val["reasoning"]
                    .as_str()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .or_else(|| {
                        val["reasoning_content"]
                            .as_str()
                            .filter(|s| !s.trim().is_empty())
                    })
                    .map(str::to_owned);
                let tool_calls: Vec<ToolCall> = val["tool_calls"]
                    .as_array()
                    .map(|tcs| {
                        tcs.iter()
                            .filter_map(|tc| {
                                let id = tc["id"].as_str()?.to_string();
                                let name = tc["function"]["name"].as_str()?.to_string();
                                let decoded = decode_tool_call_arguments_with_diagnostic(
                                    tc["function"].get("arguments"),
                                );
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
                    .unwrap_or_default();
                for tc in &tool_calls {
                    pending_tool_call_ids.insert(tc.id.clone());
                }
                messages.push(ChatMessage::Assistant {
                    content,
                    tool_calls,
                    reasoning,
                });
            },
            "tool" => {
                let tool_call_id = val["tool_call_id"].as_str().unwrap_or("").to_string();
                let has_matching_assistant = pending_tool_call_ids.remove(&tool_call_id);
                if history.is_some() && !has_matching_assistant {
                    continue;
                }
                let content = if let Some(s) = val["content"].as_str() {
                    s.to_string()
                } else {
                    val["content"].to_string()
                };
                let content = maybe_limit_tool_result_content(content, max_tool_result_bytes);
                messages.push(ChatMessage::tool(tool_call_id, content));
            },
            // tool_result entries are persisted tool execution output; convert
            // them to standard tool messages so the LLM sees its own results.
            "tool_result" => {
                let tool_call_id = val["tool_call_id"].as_str().unwrap_or("").to_string();
                let has_matching_assistant = pending_tool_call_ids.remove(&tool_call_id);
                if history.is_some() && !has_matching_assistant {
                    continue;
                }
                if let Some(reasoning) = val["reasoning"].as_str().and_then(|s| {
                    let trimmed = s.trim();
                    (!trimmed.is_empty()).then(|| trimmed.to_string())
                }) {
                    attach_reasoning_to_assistant_tool_call(
                        &mut messages,
                        &tool_call_id,
                        reasoning,
                    );
                }
                let content = if let Some(err) = val["error"].as_str() {
                    format!("Error: {err}")
                } else if let Some(result) = val.get("result") {
                    if let Some(s) = result.as_str() {
                        s.to_string()
                    } else {
                        result.to_string()
                    }
                } else {
                    String::new()
                };
                let content = maybe_limit_tool_result_content(content, max_tool_result_bytes);
                messages.push(ChatMessage::tool(tool_call_id, content));
            },
            // notice entries are UI-only informational messages.
            _ => continue,
        }
    }
    messages
}

fn attach_reasoning_to_assistant_tool_call(
    messages: &mut [ChatMessage],
    tool_call_id: &str,
    tool_reasoning: String,
) {
    for message in messages.iter_mut().rev() {
        let ChatMessage::Assistant {
            tool_calls,
            reasoning,
            ..
        } = message
        else {
            continue;
        };

        if tool_calls
            .iter()
            .any(|tool_call| tool_call.id == tool_call_id)
        {
            if reasoning.is_none() {
                *reasoning = Some(tool_reasoning);
            }
            return;
        }
    }
}
