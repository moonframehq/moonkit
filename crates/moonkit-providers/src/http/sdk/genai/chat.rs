//! GenAI 0.5 converts each HTTP chunk to UTF-8, buffers unterminated
//! events without a limit and captures tool calls by resizing a Vec to the
//! remote index. Use its typed ChatRequest and model rules, and frame the
//! supported text and inline-image subset in Moonkit.
use {
    super::{GenaiAdapter, GenaiProvider},
    crate::{Protocol, http::transport, openai_compat::UsageSnapshot},
    ::genai::chat::{ChatRole, ContentPart, ReasoningEffort},
    moonkit_llm::{ChatMessage, Error, EventStream, Result, StreamEvent},
    reqwest::{Method, RequestBuilder},
    serde_json::{Value, json},
};

impl GenaiProvider {
    pub(super) fn chat_stream(&self, messages: Vec<ChatMessage>) -> EventStream<'_> {
        let mut reasoning_tokens = 0;
        super::super::chat_stream(
            move || self.chat_request(&messages),
            move |data, usage| {
                let invalid = || Error::Protocol("invalid GenAI chat event".into());
                let mut body: Value = serde_json::from_str(data).map_err(|_| invalid())?;
                if body["type"] == "error" || !body["error"].is_null() {
                    return Err(transport::remote_error(&body).unwrap_or_else(invalid));
                }
                if !body.is_object() || (!body["choices"].is_null() && !body["choices"].is_array())
                {
                    return Err(invalid());
                }
                // GenAI includes xAI reasoning in its reported completion count.
                if self.adapter == GenaiAdapter::Xai {
                    if let Some(n) = body
                        .pointer("/usage/completion_tokens_details/reasoning_tokens")
                        .and_then(Value::as_u64)
                    {
                        reasoning_tokens = n;
                    }
                    if let Some(n) = body
                        .pointer("/usage/completion_tokens")
                        .and_then(Value::as_u64)
                    {
                        body["usage"]["completion_tokens"] =
                            json!(n.saturating_add(reasoning_tokens));
                    }
                }
                usage.update(&body);
                let choice = &body["choices"][0];
                let delta = &choice["delta"];
                if (!delta["tool_calls"].is_null()
                    && delta["tool_calls"]
                        .as_array()
                        .is_none_or(|calls| !calls.is_empty()))
                    || !delta["function_call"].is_null()
                    || matches!(
                        choice["finish_reason"].as_str(),
                        Some("tool_calls" | "function_call")
                    )
                {
                    return Err(Error::DeliveryUnknown);
                }
                if (!choice["finish_reason"].is_null() && choice["finish_reason"] != "stop")
                    || (!delta.is_null() && !delta.is_object())
                {
                    return Err(invalid());
                }
                let mut events = Vec::new();
                for (key, kind) in [
                    (
                        "reasoning_content",
                        StreamEvent::ReasoningDelta as fn(String) -> StreamEvent,
                    ),
                    ("reasoning", StreamEvent::ReasoningDelta),
                    ("content", StreamEvent::Delta),
                ] {
                    if delta[key].is_null() || (key == "reasoning" && !events.is_empty()) {
                        continue;
                    }
                    let text = delta[key].as_str().ok_or_else(invalid)?;
                    if !text.is_empty() {
                        events.push(kind(text.to_owned()));
                    }
                }
                Ok(events)
            },
            |usage: &UsageSnapshot| usage.finish_with(self.accounting),
        )
    }

    pub(super) fn wire_messages(&self, messages: &[ChatMessage]) -> Result<Vec<Value>> {
        let request = self.request(messages, &[])?;
        let mut chat = Vec::with_capacity(request.messages.len());
        for message in request.messages {
            let role = match message.role {
                ChatRole::Assistant => "assistant",
                ChatRole::System => "system",
                ChatRole::User => "user",
                ChatRole::Tool => {
                    return Err(Error::UnsupportedTools {
                        provider: self.endpoint.provider.clone(),
                    });
                },
            };
            let content = if message.content.is_text_only() {
                Value::String(message.content.into_joined_texts().unwrap_or_default())
            } else {
                let mut parts = Vec::new();
                for part in message.content {
                    let value = match part {
                        ContentPart::Text(text) => json!({"type":"text","text":text}),
                        ContentPart::Binary(image)
                            if image.is_image() && self.adapter == GenaiAdapter::Anthropic =>
                        {
                            let ::genai::chat::BinarySource::Base64(data) = image.source else {
                                return Err(Error::InvalidRequest("expected inline image".into()));
                            };
                            json!({"type":"image","source":{"type":"base64","media_type":image.content_type,"data":data}})
                        },
                        ContentPart::Binary(image) if image.is_image() => {
                            json!({"type":"image_url","image_url":{"url":image.into_url()}})
                        },
                        ContentPart::Binary(_)
                        | ContentPart::ToolCall(_)
                        | ContentPart::ToolResponse(_)
                        | ContentPart::ThoughtSignature(_) => {
                            return Err(Error::InvalidRequest("unsupported GenAI content".into()));
                        },
                    };
                    parts.push(value);
                }
                Value::Array(parts)
            };
            chat.push(json!({"role":role,"content":content}));
        }
        Ok(chat)
    }

    fn chat_request(&self, messages: &[ChatMessage]) -> Result<RequestBuilder> {
        let chat = self.wire_messages(messages)?;
        let mut body = json!({"model":self.model,"messages":chat,"stream":true,"stream_options":{"include_usage":true}});
        if self.adapter == GenaiAdapter::OpenAI {
            let (effort, model) = ReasoningEffort::from_model_name(&self.model);
            if let Some(keyword) = effort.and_then(|e| e.as_keyword()) {
                body["reasoning_effort"] = json!(keyword);
            }
            body["model"] = json!(model);
        }
        if self.adapter == GenaiAdapter::Fireworks {
            if !self.model.contains('/') {
                body["model"] = json!(format!("accounts/fireworks/models/{}", self.model));
            }
            body["max_tokens"] = json!(256_000);
        }
        let endpoint = self
            .endpoint
            .clone()
            .with_protocol(Protocol::ChatCompletions);
        Ok(endpoint
            .request(Method::POST, "chat/completions")?
            .json(&body))
    }
}
