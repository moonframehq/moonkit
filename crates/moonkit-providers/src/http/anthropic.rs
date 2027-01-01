use {
    super::Provider,
    moonkit_llm::{ChatMessage, ContentPart, ToolCall, UserContent},
};

pub(super) fn check_stop(message: &serde_json::Value) -> moonkit_llm::Result<()> {
    use moonkit_llm::Error;
    if !message["stop_reason"].is_null() && !message["stop_reason"].is_string() {
        return Err(Error::Protocol("invalid message stop reason".into()));
    }
    match message["stop_reason"].as_str() {
        Some("model_context_window_exceeded") => Err(Error::ContextLengthInterrupted),
        Some("max_tokens" | "refusal" | "pause_turn") => {
            Err(Error::Protocol("message interrupted".into()))
        },
        _ => Ok(()),
    }
}

impl Provider {
    pub(super) fn apply_thinking(&self, body: &mut serde_json::Value) {
        use moonkit_llm::ReasoningEffort;
        let Some(effort) = self.reasoning_effort else {
            return;
        };
        let budget_tokens: u64 = match effort {
            ReasoningEffort::Minimal => 1024,
            ReasoningEffort::Low => 4096,
            ReasoningEffort::Medium => 10240,
            ReasoningEffort::High => 32768,
            ReasoningEffort::ExtraHigh | ReasoningEffort::Max => 65536,
        };
        body["thinking"] = serde_json::json!({
            "type": "enabled",
            "budget_tokens": budget_tokens,
        });
        // Extended thinking requires higher max_tokens than budget_tokens.
        if let Some(max_tokens) = body["max_tokens"].as_u64()
            && max_tokens <= budget_tokens
        {
            body["max_tokens"] = serde_json::json!(budget_tokens + 4096);
        }
    }
}
pub(super) fn to_anthropic_tools(tools: &[serde_json::Value]) -> Vec<serde_json::Value> {
    tools
        .iter()
        .map(|t| {
            serde_json::json!({
                "name": t["name"],
                "description": t["description"].as_str().unwrap_or_default(),
                "input_schema": t["parameters"],
            })
        })
        .collect()
}

/// Parse tool_use blocks from an Anthropic response.
pub(super) fn parse_tool_calls(content: &[serde_json::Value]) -> Vec<ToolCall> {
    content
        .iter()
        .filter_map(|block| {
            if block["type"].as_str() == Some("tool_use") {
                Some(ToolCall {
                    id: block["id"].as_str().unwrap_or("").to_string(),
                    name: block["name"].as_str().unwrap_or("").to_string(),
                    arguments: block["input"].clone(),
                    argument_diagnostic: None,
                    metadata: None,
                })
            } else {
                None
            }
        })
        .collect()
}

pub(super) fn to_anthropic_messages(
    messages: &[ChatMessage],
    caching: bool,
) -> (Option<serde_json::Value>, Vec<serde_json::Value>) {
    let mut system_text: Option<String> = None;
    let mut out = Vec::new();

    for msg in messages {
        match msg {
            ChatMessage::System { content } => {
                system_text = Some(match system_text {
                    Some(existing) => format!("{existing}\n\n{content}"),
                    None => content.clone(),
                });
            },
            ChatMessage::User { content, name } => {
                // Anthropic doesn't have a `name` field — prepend `[name]: ` to content.
                let prefix = name
                    .as_ref()
                    .map(|n| format!("[{n}]: "))
                    .unwrap_or_default();
                match content {
                    UserContent::Text(text) => {
                        let content_str = format!("{prefix}{text}");
                        out.push(serde_json::json!({"role": "user", "content": content_str}));
                    },
                    UserContent::Multimodal(parts) => {
                        let mut prefixed_first_text = false;
                        let mut blocks: Vec<serde_json::Value> = parts
                            .iter()
                            .map(|part| match part {
                                ContentPart::Text(text) => {
                                    let content = if !prefix.is_empty() && !prefixed_first_text {
                                        prefixed_first_text = true;
                                        format!("{prefix}{text}")
                                    } else {
                                        text.clone()
                                    };
                                    serde_json::json!({"type": "text", "text": content})
                                },
                                ContentPart::Image { media_type, data } => {
                                    serde_json::json!({
                                        "type": "image",
                                        "source": {
                                            "type": "base64",
                                            "media_type": media_type,
                                            "data": data,
                                        }
                                    })
                                },
                            })
                            .collect();
                        // If name prefix is present but no text block exists, prepend one.
                        if !prefix.is_empty()
                            && !blocks.iter().any(|b| b["type"].as_str() == Some("text"))
                        {
                            blocks.insert(
                                0,
                                serde_json::json!({"type": "text", "text": prefix.trim_end()}),
                            );
                        }
                        out.push(serde_json::json!({"role": "user", "content": blocks}));
                    },
                }
            },
            ChatMessage::Assistant {
                content,
                tool_calls,
                ..
            } => {
                if tool_calls.is_empty() {
                    out.push(serde_json::json!({
                        "role": "assistant",
                        "content": content.as_deref().unwrap_or(""),
                    }));
                } else {
                    let mut blocks = Vec::new();
                    for (index, tc) in tool_calls.iter().enumerate() {
                        blocks.extend(super::replay::blocks(super::Protocol::Anthropic, tc));
                        if index == 0
                            && let Some(text) = content
                            && !text.is_empty()
                        {
                            blocks.push(serde_json::json!({"type": "text", "text": text}));
                        }
                        blocks.push(serde_json::json!({
                            "type": "tool_use",
                            "id": tc.id,
                            "name": tc.name,
                            "input": tc.arguments,
                        }));
                    }
                    out.push(serde_json::json!({"role": "assistant", "content": blocks}));
                }
            },
            ChatMessage::Tool {
                tool_call_id,
                content,
            } => {
                let result = serde_json::json!({
                    "type": "tool_result",
                    "tool_use_id": tool_call_id,
                    "content": content,
                });
                // Parallel calls share one user turn. Only coalesce other
                // tool results, never a preceding user prompt or image.
                if let Some(last) = out.last_mut()
                    && last["role"] == "user"
                    && let Some(blocks) = last["content"].as_array_mut()
                    && blocks.first().is_some_and(|b| b["type"] == "tool_result")
                {
                    blocks.push(result);
                    continue;
                }
                out.push(serde_json::json!({"role":"user","content":[result]}));
            },
        }
    }

    let system_value = system_text.map(|text| {
        if caching {
            // Content-block array with cache_control on the last block.
            serde_json::json!([{
                "type": "text",
                "text": text,
                "cache_control": { "type": "ephemeral" }
            }])
        } else {
            // Plain string — no caching.
            serde_json::Value::String(text)
        }
    });

    if caching {
        inject_cache_control_on_last_user_message(&mut out);
    }

    (system_value, out)
}

/// Find the last user message in the output array and add `cache_control`
/// to its final content block, enabling Anthropic prompt caching on the
/// conversation prefix.
fn inject_cache_control_on_last_user_message(messages: &mut [serde_json::Value]) {
    let cache_control = serde_json::json!({ "type": "ephemeral" });

    let Some(last_user) = messages
        .iter_mut()
        .rev()
        .find(|m| m.get("role").and_then(serde_json::Value::as_str) == Some("user"))
    else {
        return;
    };

    match last_user.get_mut("content") {
        // String content — convert to content-block array with cache_control.
        Some(content) if content.is_string() => {
            let text = content.as_str().unwrap_or_default().to_string();
            last_user["content"] = serde_json::json!([{
                "type": "text",
                "text": text,
                "cache_control": cache_control
            }]);
        },
        // Array content — add cache_control to the last block.
        Some(content) if content.is_array() => {
            if let Some(last_block) = content.as_array_mut().and_then(|arr| arr.last_mut()) {
                last_block["cache_control"] = cache_control;
            }
        },
        _ => {},
    }
}
fn formatted_model_name(model_id: &str) -> String {
    let raw = model_id.strip_prefix("claude-").unwrap_or(model_id);
    let mut pieces = Vec::new();
    let chunks: Vec<&str> = raw.split('-').filter(|chunk| !chunk.is_empty()).collect();
    let mut index = 0usize;
    while index < chunks.len() {
        let chunk = chunks[index];
        let piece = if chunk.chars().all(|ch| ch.is_ascii_digit()) && chunk.len() == 1 {
            if let Some(next) = chunks.get(index + 1)
                && next.chars().all(|ch| ch.is_ascii_digit())
                && next.len() == 1
            {
                index += 1;
                format!("{chunk}.{next}")
            } else {
                chunk.to_string()
            }
        } else if chunk.chars().all(|ch| ch.is_ascii_digit()) && chunk.len() == 8 {
            let year = &chunk[0..4];
            let month = &chunk[4..6];
            let day = &chunk[6..8];
            format!("{year}-{month}-{day}")
        } else {
            let mut chars = chunk.chars();
            match chars.next() {
                Some(first) => {
                    let mut out = String::new();
                    out.push(first.to_ascii_uppercase());
                    out.push_str(chars.as_str());
                    out
                },
                None => continue,
            }
        };
        pieces.push(piece);
        index += 1;
    }

    if pieces.is_empty() {
        return model_id.to_string();
    }

    format!("Claude {}", pieces.join(" "))
}

fn normalize_display_name(model_id: &str, display_name: Option<&str>) -> String {
    let normalized = display_name
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(model_id);
    if normalized == model_id {
        return formatted_model_name(model_id);
    }
    normalized.to_string()
}

fn parse_model_entry(entry: &serde_json::Value) -> Option<crate::DiscoveredModel> {
    let obj = entry.as_object()?;
    let model_id = obj.get("id").and_then(serde_json::Value::as_str)?;

    if !crate::is_chat_capable_model(model_id) {
        return None;
    }

    let display_name = obj.get("display_name").and_then(serde_json::Value::as_str);

    let mut model =
        crate::DiscoveredModel::new(model_id, normalize_display_name(model_id, display_name));
    model.capabilities = crate::catalog::advertised_capabilities(
        entry,
        model_id,
        crate::ContextWindowFallbackScope::Generic,
        None,
    );
    Some(model)
}

pub(super) fn parse_models_payload(value: &serde_json::Value) -> Vec<crate::DiscoveredModel> {
    let entries = value
        .get("data")
        .and_then(serde_json::Value::as_array)
        .or_else(|| value.as_array())
        .cloned()
        .unwrap_or_default();

    let mut models = Vec::new();
    let mut seen = std::collections::HashSet::new();
    for entry in entries {
        if let Some(model) = parse_model_entry(&entry)
            && seen.insert(model.id.clone())
        {
            models.push(model);
        }
    }

    models
}

pub(super) fn mark_recommended_models(models: &mut [crate::DiscoveredModel]) {
    for model in models.iter_mut().take(3) {
        model.recommended = true;
    }
}
