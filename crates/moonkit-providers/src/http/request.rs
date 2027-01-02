use std::collections::{HashMap, HashSet};

use {
    crate::{
        model_id::capability_model_id,
        openai_compat::{
            derive_prompt_cache_key, split_responses_instructions_and_input_for_model,
        },
        raw_model_id,
    },
    moonkit_llm::{AgentToolControls, ChatMessage},
};

use super::{
    Provider,
    policies::{CacheControlPolicy, ReasoningEffortPolicy, SystemMessageRewriteStrategy},
};

fn matches_model_prefix(model: &str, prefixes: &[&str]) -> bool {
    let raw = raw_model_id(model).to_ascii_lowercase();
    let capability = capability_model_id(model).to_ascii_lowercase();
    prefixes
        .iter()
        .any(|prefix| raw.starts_with(prefix) || capability.starts_with(prefix))
}

pub(super) struct ResponsesBody {
    pub(super) fields: serde_json::Value,
    pub(super) tools: Option<std::sync::Arc<Vec<serde_json::Value>>>,
}

impl Provider {
    pub(super) fn prepare_responses_sse_body(
        &self,
        messages: Vec<ChatMessage>,
        tools: &[serde_json::Value],
        options: &AgentToolControls,
    ) -> ResponsesBody {
        let (instructions, input) =
            split_responses_instructions_and_input_for_model(&self.model, messages);
        let mut body = serde_json::json!({
            "model": self.model,
            "input": null,
            "stream": true,
        });
        body["input"] = serde_json::Value::Array(input);
        if let Some(instructions) = instructions {
            body["instructions"] = serde_json::Value::String(instructions);
        }
        if !matches!(self.cache_retention, moonkit_llm::CacheRetention::None)
            && let Some(cache_key) = options
                .session_key
                .as_deref()
                .and_then(derive_prompt_cache_key)
        {
            body["prompt_cache_key"] = serde_json::Value::String(cache_key);
        }
        let mut shared = None;
        if !tools.is_empty() {
            let converted = self
                .endpoint
                .schemas
                .responses(tools, self.needs_strict_tools());
            // WebSockets edit the JSON tree. Keep an owned list there and
            // whenever provider policy needs to rewrite the cached schemas.
            if matches!(self.channel, super::Channel::Sse)
                && !self.rejects_null_in_enums()
                && !self.omits_strict_tool_field()
            {
                // Preserve the field's position for the streaming serializer.
                body["tools"] = serde_json::Value::Null;
                shared = Some(converted);
            } else {
                let mut converted = std::sync::Arc::unwrap_or_clone(converted);
                for function in &mut converted {
                    self.apply_tool_policy(function);
                }
                body["tools"] = serde_json::Value::Array(converted);
            }
        }

        if matches!(self.endpoint.backend, super::backend::Backend::Codex(_)) {
            // Codex requires a nonempty top-level instruction even when GPT-6.2
            // receives its cacheable instructions in the first developer item.
            if body["instructions"]
                .as_str()
                .is_none_or(|text| text.is_empty())
            {
                let instruction = if body["input"][0]["role"] == "developer" {
                    "Follow the developer instructions."
                } else {
                    "You are a helpful assistant."
                };
                body["instructions"] = serde_json::json!(instruction);
            }
            body["store"] = serde_json::json!(false);
            body["include"] = serde_json::json!(["reasoning.encrypted_content"]);
            body["text"] = serde_json::json!({"verbosity":"medium"});
            if let Some(effort) = self.reasoning_effort {
                body["reasoning"] = serde_json::json!({"effort":effort.as_str()});
            }
            return ResponsesBody {
                fields: body,
                tools: shared,
            };
        }
        self.apply_reasoning_effort_responses(&mut body);
        ResponsesBody {
            fields: body,
            tools: shared,
        }
    }

    /// For OpenRouter Anthropic models, inject `cache_control` breakpoints
    /// on the system message and the last user message to enable prompt
    /// caching passthrough to Anthropic.
    pub(super) fn apply_openrouter_cache_control(&self, messages: &mut [serde_json::Value]) {
        if !matches!(
            self.capabilities.cache_control_policy,
            CacheControlPolicy::OpenRouterAnthropic
        ) || !self.model.starts_with("anthropic/")
            || matches!(self.cache_retention, moonkit_llm::CacheRetention::None)
        {
            return;
        }

        let cache_control = serde_json::json!({ "type": "ephemeral" });

        // Add cache_control to the system message content.
        for msg in messages.iter_mut() {
            if msg.get("role").and_then(serde_json::Value::as_str) != Some("system") {
                continue;
            }
            match msg.get_mut("content") {
                Some(content) if content.is_string() => {
                    let text = content.as_str().unwrap_or_default().to_string();
                    msg["content"] = serde_json::json!([{
                        "type": "text",
                        "text": text,
                        "cache_control": cache_control
                    }]);
                },
                Some(content) if content.is_array() => {
                    if let Some(last) = content.as_array_mut().and_then(|a| a.last_mut()) {
                        last["cache_control"] = cache_control.clone();
                    }
                },
                _ => {},
            }
            break;
        }

        // Add cache_control to the last user message.
        if let Some(last_user) = messages
            .iter_mut()
            .rev()
            .find(|m| m.get("role").and_then(serde_json::Value::as_str) == Some("user"))
        {
            match last_user.get_mut("content") {
                Some(content) if content.is_string() => {
                    let text = content.as_str().unwrap_or_default().to_string();
                    last_user["content"] = serde_json::json!([{
                        "type": "text",
                        "text": text,
                        "cache_control": cache_control
                    }]);
                },
                Some(content) if content.is_array() => {
                    if let Some(last) = content.as_array_mut().and_then(|a| a.last_mut()) {
                        last["cache_control"] = cache_control;
                    }
                },
                _ => {},
            }
        }
    }

    /// Returns `true` when tool schemas should use OpenAI strict mode.
    ///
    /// Strict mode is an OpenAI-specific feature that adds `additionalProperties:
    /// false` and forces all properties into the `required` array (making
    /// originally-optional ones nullable via array-form types like
    /// `["boolean", "null"]`).
    ///
    /// The `strict_tools` config field overrides auto-detection when set.
    /// When unset, providers whose backends reject array-form types default to
    /// non-strict: OpenRouter (proxies to Google, Anthropic, Meta, etc.),
    /// Gemini direct, and Vertex AI (`googleapis.com`).
    pub(super) fn needs_strict_tools(&self) -> bool {
        if let Some(explicit) = self.strict_tools_override {
            return explicit;
        }
        if !self.capabilities.non_strict_tools_model_prefixes.is_empty() {
            let raw_model = raw_model_id(&self.model).to_ascii_lowercase();
            if self
                .capabilities
                .non_strict_tools_model_prefixes
                .iter()
                .any(|prefix| raw_model.starts_with(prefix))
            {
                return false;
            }
        }
        self.capabilities.default_strict_tools
    }

    fn requires_reasoning_content_on_tool_messages(&self) -> bool {
        if let Some(explicit) = self.reasoning_content_override {
            return explicit;
        }
        if self.capabilities.default_reasoning_content_on_tool_messages {
            return true;
        }
        matches_model_prefix(
            &self.model,
            self.capabilities.reasoning_content_model_prefixes,
        )
    }

    fn requires_gemini_tool_call_extra_content(&self) -> bool {
        self.capabilities.requires_gemini_tool_call_extra_content
    }

    /// Whether this provider rejects `null` in JSON Schema `enum` arrays.
    ///
    /// Fireworks AI returns 400 "could not translate the enum None" when
    /// any tool schema contains `null` in an `enum` array. For these
    /// providers, `strip_null_from_typed_enums` is applied after strict-mode
    /// patching so type-level nullability (`["string", "null"]`) remains
    /// but the redundant null is removed from enum arrays (issue #848).
    fn rejects_null_in_enums(&self) -> bool {
        self.capabilities.rejects_null_in_enums
    }

    fn omits_strict_tool_field(&self) -> bool {
        self.capabilities.omits_strict_tool_field
    }

    /// Convert raw tool schemas into the provider-compatible Chat
    /// Completions format, applying all provider-specific post-processing.
    ///
    /// Centralises strict-mode patching, null-enum stripping, and any
    /// future provider quirks so callers (streaming, completion) don't
    /// duplicate the logic.
    pub(super) fn prepare_chat_tools(&self, tools: &[serde_json::Value]) -> Vec<serde_json::Value> {
        let mut converted = self.endpoint.schemas.chat(tools, self.needs_strict_tools());

        for tool in &mut converted {
            self.apply_tool_policy(&mut tool["function"]);
        }
        converted
    }

    fn apply_tool_policy(&self, function: &mut serde_json::Value) {
        if self.rejects_null_in_enums() {
            crate::openai_compat::strip_null_from_typed_enums(&mut function["parameters"]);
        }
        if self.omits_strict_tool_field()
            && let Some(object) = function.as_object_mut()
        {
            object.remove("strict");
        }
    }

    /// Some backends ship chat templates that only accept a single system
    /// message at the front of the conversation. Qwen-based OpenAI-compatible
    /// backends commonly behave this way (e.g. llama.cpp chat templates).
    fn requires_single_leading_system_message(&self) -> bool {
        if !self.capabilities.qwen_models_require_single_leading_system {
            return false;
        }
        raw_model_id(&self.model)
            .to_ascii_lowercase()
            .contains("qwen")
    }

    fn system_message_rewrite_strategy(&self) -> SystemMessageRewriteStrategy {
        if self.requires_single_leading_system_message() {
            return SystemMessageRewriteStrategy::MergeLeadingSystem;
        }
        self.capabilities.system_message_rewrite
    }

    /// Rewrite system messages for providers with stricter chat template rules.
    ///
    /// MiniMax's `/v1/chat/completions` endpoint returns error 2013 for
    /// `role: "system"` entries and silently ignores a top-level `"system"`
    /// field. The only reliable way to deliver the system prompt is to
    /// inline it into the first user message.
    ///
    /// Qwen-based OpenAI-compatible backends often only accept a single system
    /// message at the very front. For those, join all system messages with
    /// blank lines and emit exactly one leading `role: "system"` message.
    ///
    /// Must be called on the request body **after** it is fully assembled.
    pub(super) fn apply_system_prompt_rewrite(&self, body: &mut serde_json::Value) {
        let rewrite_strategy = self.system_message_rewrite_strategy();
        if matches!(rewrite_strategy, SystemMessageRewriteStrategy::None) {
            return;
        }
        let Some(messages) = body
            .get_mut("messages")
            .and_then(serde_json::Value::as_array_mut)
        else {
            return;
        };
        let mut system_parts = Vec::new();
        messages.retain(|msg| {
            if msg.get("role").and_then(serde_json::Value::as_str) == Some("system") {
                if let Some(content) = msg.get("content").and_then(serde_json::Value::as_str)
                    && !content.is_empty()
                {
                    system_parts.push(content.to_string());
                }
                return false;
            }
            true
        });
        if system_parts.is_empty() {
            return;
        }
        let system_text = system_parts.join("\n\n");

        if matches!(
            rewrite_strategy,
            SystemMessageRewriteStrategy::MergeLeadingSystem
        ) {
            messages.insert(
                0,
                serde_json::json!({
                    "role": "system",
                    "content": system_text,
                }),
            );
            return;
        }

        // Find the first user message and prepend system content to it.
        let system_block =
            format!("[System Instructions]\n{system_text}\n[End System Instructions]\n\n");
        if let Some(first_user) = messages
            .iter_mut()
            .find(|m| m.get("role").and_then(serde_json::Value::as_str) == Some("user"))
        {
            match first_user.get("content").cloned() {
                Some(serde_json::Value::String(s)) => {
                    first_user["content"] = serde_json::Value::String(format!("{system_block}{s}"));
                },
                Some(serde_json::Value::Array(mut arr)) => {
                    // Multimodal content (text + images): prepend as a text block.
                    arr.insert(
                        0,
                        serde_json::json!({ "type": "text", "text": system_block }),
                    );
                    first_user["content"] = serde_json::Value::Array(arr);
                },
                _ => {
                    first_user["content"] = serde_json::Value::String(system_block);
                },
            }
        } else {
            // No user message yet (e.g. probe); insert a synthetic user message.
            messages.insert(
                0,
                serde_json::json!({
                    "role": "user",
                    "content": format!("[System Instructions]\n{system_text}\n[End System Instructions]")
                }),
            );
        }
    }

    pub(super) fn serialize_messages_for_request(
        &self,
        messages: &[ChatMessage],
    ) -> Vec<serde_json::Value> {
        let needs_reasoning_content = self.requires_reasoning_content_on_tool_messages();
        let replays_optional_reasoning = self.reasoning_content_override != Some(false)
            && matches_model_prefix(
                &self.model,
                self.capabilities.optional_reasoning_content_model_prefixes,
            );
        let needs_gemini_tool_call_extra_content = self.requires_gemini_tool_call_extra_content();
        let strip_name = !self.capabilities.supports_user_name;
        let mut remapped_tool_call_ids = HashMap::new();
        let mut used_tool_call_ids = HashSet::new();
        let mut out = Vec::with_capacity(messages.len());

        for message in messages {
            let assistant_reasoning = match message {
                ChatMessage::Assistant { reasoning, .. } => reasoning.as_deref(),
                ChatMessage::System { .. }
                | ChatMessage::User { .. }
                | ChatMessage::Tool { .. } => None,
            };
            let mut value = message.to_openai_value();

            // Strip the `name` field for providers that reject it entirely.
            if strip_name && let Some(obj) = value.as_object_mut() {
                obj.remove("name");
            }

            if let Some(tool_calls) = value
                .get_mut("tool_calls")
                .and_then(serde_json::Value::as_array_mut)
            {
                for tool_call in tool_calls {
                    let Some(tool_call_id) =
                        tool_call.get("id").and_then(serde_json::Value::as_str)
                    else {
                        continue;
                    };
                    let mapped_id = assign_openai_tool_call_id(
                        tool_call_id,
                        &mut remapped_tool_call_ids,
                        &mut used_tool_call_ids,
                    );
                    tool_call["id"] = serde_json::Value::String(mapped_id);

                    if needs_gemini_tool_call_extra_content
                        && let Some(thought_signature) = tool_call
                            .as_object_mut()
                            .and_then(|obj| obj.remove("thought_signature"))
                    {
                        tool_call["extra_content"]["google"]["thought_signature"] =
                            thought_signature;
                    }
                }
            } else if value.get("role").and_then(serde_json::Value::as_str) == Some("tool")
                && let Some(tool_call_id) = value
                    .get("tool_call_id")
                    .and_then(serde_json::Value::as_str)
            {
                let mapped_id = remapped_tool_call_ids
                    .get(tool_call_id)
                    .cloned()
                    .unwrap_or_else(|| {
                        assign_openai_tool_call_id(
                            tool_call_id,
                            &mut remapped_tool_call_ids,
                            &mut used_tool_call_ids,
                        )
                    });
                value["tool_call_id"] = serde_json::Value::String(mapped_id);
            }

            if (replays_optional_reasoning
                || (self.endpoint.preset == "custom"
                    && self.reasoning_content_override != Some(false)
                    && super::replay::replays_reasoning(message)))
                && let Some(reasoning) = assistant_reasoning.filter(|text| !text.is_empty())
            {
                value["reasoning_content"] = serde_json::Value::String(reasoning.to_owned());
            }

            if needs_reasoning_content {
                let is_assistant =
                    value.get("role").and_then(serde_json::Value::as_str) == Some("assistant");
                let has_tool_calls = value
                    .get("tool_calls")
                    .and_then(serde_json::Value::as_array)
                    .is_some_and(|calls| !calls.is_empty());

                if is_assistant && has_tool_calls {
                    let reasoning_content = assistant_reasoning
                        .map(str::to_string)
                        .or_else(|| {
                            value
                                .get("content")
                                .and_then(serde_json::Value::as_str)
                                .map(str::to_string)
                        })
                        .unwrap_or_default();

                    if value.get("content").is_none() {
                        value["content"] = serde_json::Value::String(String::new());
                    }

                    if value.get("reasoning_content").is_none() {
                        value["reasoning_content"] = serde_json::Value::String(reasoning_content);
                    }
                }
            }

            out.push(value);
        }

        out
    }
}

const OPENAI_MAX_TOOL_CALL_ID_LEN: usize = 40;

fn short_stable_hash(value: &str) -> String {
    use std::hash::{Hash, Hasher};

    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    value.hash(&mut hasher);
    format!("{:016x}", hasher.finish())
}

fn base_openai_tool_call_id(raw: &str) -> String {
    let mut cleaned: String = raw
        .chars()
        .map(|ch| {
            if ch.is_ascii_alphanumeric() || matches!(ch, '_' | '-') {
                ch
            } else {
                '_'
            }
        })
        .collect();

    if cleaned.is_empty() {
        cleaned = "call".to_string();
    }

    if cleaned.len() <= OPENAI_MAX_TOOL_CALL_ID_LEN {
        return cleaned;
    }

    let hash = short_stable_hash(raw);
    let keep = OPENAI_MAX_TOOL_CALL_ID_LEN.saturating_sub(hash.len() + 1);
    cleaned.truncate(keep);
    if cleaned.is_empty() {
        return format!("call-{hash}");
    }
    format!("{cleaned}-{hash}")
}

fn disambiguate_tool_call_id(base: &str, nonce: usize) -> String {
    let suffix = format!("-{nonce}");
    let keep = OPENAI_MAX_TOOL_CALL_ID_LEN.saturating_sub(suffix.len());

    let mut value = base.to_string();
    if value.len() > keep {
        value.truncate(keep);
    }
    if value.is_empty() {
        value = "call".to_string();
        if value.len() > keep {
            value.truncate(keep);
        }
    }
    format!("{value}{suffix}")
}

fn assign_openai_tool_call_id(
    raw: &str,
    remapped_tool_call_ids: &mut HashMap<String, String>,
    used_tool_call_ids: &mut HashSet<String>,
) -> String {
    if let Some(existing) = remapped_tool_call_ids.get(raw) {
        return existing.clone();
    }

    let base = base_openai_tool_call_id(raw);
    let mut candidate = base.clone();
    let mut nonce = 1usize;
    while used_tool_call_ids.contains(&candidate) {
        candidate = disambiguate_tool_call_id(&base, nonce);
        nonce = nonce.saturating_add(1);
    }

    used_tool_call_ids.insert(candidate.clone());
    remapped_tool_call_ids.insert(raw.to_string(), candidate.clone());
    candidate
}

impl Provider {
    pub(crate) fn reasoning_effort_str(&self) -> Option<&'static str> {
        use moonkit_llm::ReasoningEffort;
        match self.capabilities.reasoning_effort_policy {
            ReasoningEffortPolicy::Unsupported => None,
            ReasoningEffortPolicy::DeepSeek | ReasoningEffortPolicy::Zai => {
                self.reasoning_effort.map(|e| match e {
                    ReasoningEffort::Minimal | ReasoningEffort::Low => "low",
                    ReasoningEffort::Medium
                    | ReasoningEffort::High
                    | ReasoningEffort::ExtraHigh => "high",
                    ReasoningEffort::Max => "max",
                })
            },
            ReasoningEffortPolicy::KimiMax => self.reasoning_effort.map(|_| "max"),
            ReasoningEffortPolicy::OpenAi => self.reasoning_effort.map(|e| match e {
                ReasoningEffort::Minimal => "low",
                ReasoningEffort::Low => "low",
                ReasoningEffort::Medium => "medium",
                ReasoningEffort::High => "high",
                ReasoningEffort::ExtraHigh | ReasoningEffort::Max => "high",
            }),
        }
    }

    /// Apply `reasoning_effort` for the **Chat Completions** API (used by
    /// `complete()` and `stream_with_tools_sse()`).
    ///
    /// Format: `"reasoning_effort": "high"` (top-level string field).
    pub(crate) fn apply_reasoning_effort_chat(&self, body: &mut serde_json::Value) {
        if let Some(effort) = self.reasoning_effort_str() {
            body["reasoning_effort"] = serde_json::json!(effort);
            if matches!(
                self.capabilities.reasoning_effort_policy,
                ReasoningEffortPolicy::DeepSeek | ReasoningEffortPolicy::Zai
            ) {
                body["thinking"] = serde_json::json!({ "type": "enabled" });
            }
        }
    }

    /// Apply `reasoning_effort` for the **Responses** API (used by
    /// `stream_with_tools_websocket()`).
    ///
    /// Format: `"reasoning": { "effort": "high" }` (nested object).
    pub(crate) fn apply_reasoning_effort_responses(&self, body: &mut serde_json::Value) {
        if let Some(effort) = self.reasoning_effort_str() {
            body["reasoning"] = serde_json::json!({ "effort": effort });
        }
    }
}
