//! Preserve GenAI 0.5's Anthropic request defaults. Its response reader
//! shares the same unbounded, per-chunk UTF-8 parser as its Chat adapters.
use {
    super::GenaiProvider,
    crate::{
        Protocol,
        http::{sse, transport},
    },
    futures_util::StreamExt,
    moonkit_llm::{ChatMessage, Error, EventStream, Result, StreamEvent},
    reqwest::{Method, RequestBuilder},
    serde_json::json,
};

impl GenaiProvider {
    pub(super) fn anthropic_stream(&self, messages: Vec<ChatMessage>) -> EventStream<'_> {
        transport::events(async_stream::try_stream! {
            let req = self.anthropic_request(&messages)?;
            let response = transport::inference(req).await?;
            let mut events = sse::events(Protocol::Anthropic, response);
            while let Some(event) = events.next().await {
                let event = event.map_err(transport::after_acceptance)?;
                if matches!(event, StreamEvent::ToolCallStart { .. }) {
                    Err(Error::DeliveryUnknown)?;
                }
                yield event;
            }
        })
    }

    fn anthropic_request(&self, messages: &[ChatMessage]) -> Result<RequestBuilder> {
        let mut systems = Vec::new();
        let mut chat = Vec::new();
        for msg in self.wire_messages(messages)? {
            if msg["role"] == "system" {
                if let Some(text) = msg["content"].as_str() {
                    systems.push(text.to_owned());
                }
                continue;
            }
            chat.push(msg);
        }
        let (model, effort) = match self.model.rsplit_once('-') {
            Some((model, "low" | "minimal" | "None")) => (model, Some(("low", 1024))),
            Some((model, "medium")) => (model, Some(("medium", 8000))),
            Some((model, "high")) => (model, Some(("high", 24000))),
            _ => (self.model.as_str(), None),
        };
        let max_tokens = if model.contains("claude-opus-4") && !model.contains("claude-opus-4-5") {
            32000
        } else if model.contains("claude-3-5") {
            8192
        } else if model.contains("3-opus") || model.contains("3-haiku") {
            4096
        } else {
            64000
        };
        let mut body = json!({"model":model,"stream":true,"messages":chat,"max_tokens":max_tokens});
        if !systems.is_empty() {
            body["system"] = json!(systems.join("\n\n"));
        }
        if let Some((level, budget)) = effort {
            body["thinking"] = json!({"type":"enabled","budget_tokens":budget});
            if model.contains("opus-4-5") {
                body["output_config"] = json!({"effort":level});
            }
        }
        let endpoint = self.endpoint.clone().with_protocol(Protocol::Anthropic);
        Ok(endpoint
            .request(Method::POST, "messages")?
            .header("anthropic-beta", "effort-2025-11-24")
            .json(&body))
    }
}
