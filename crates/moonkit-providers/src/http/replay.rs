//! Private continuity belongs to the same approved model destination. A
//! caller switching destinations must explicitly prepare portable history.
use {
    super::{Endpoint, Protocol, Provider, backend::Backend},
    moonkit_llm::{ChatMessage, Error, Result, ToolCall},
    serde_json::{Map, Value, json},
    sha2::{Digest, Sha256},
};

const SCOPE: &str = "_moonkit_scope";
const BLOCKS: &str = "_moonkit_blocks";
const REASONING: &str = "_moonkit_reasoning_content";

type Metadata = Option<Map<String, Value>>;

impl Endpoint {
    pub(super) fn scope(&self, model: &str, adapter: &str) -> String {
        let mut hash = Sha256::new();
        let mut add = |part: &[u8]| {
            hash.update((part.len() as u64).to_be_bytes());
            hash.update(part);
        };
        for part in [
            "moonkit-history-v1",
            self.base.as_str().trim_end_matches('/'),
            &self.provider,
            &self.preset,
            model,
            adapter,
        ] {
            add(part.as_bytes());
        }
        add(match self.protocol {
            Protocol::ChatCompletions => b"chat",
            Protocol::Responses => b"responses",
            Protocol::Anthropic => b"messages",
        });
        // A token can rotate during a turn. Never fingerprint credentials.
        match &self.backend {
            Backend::Codex(Some(account)) => {
                add(b"codex");
                add(account.as_bytes());
            },
            Backend::Kimi(device) => {
                add(b"kimi");
                add(device.as_bytes());
            },
            Backend::Codex(None)
            | Backend::Compatible
            | Backend::Zen
            | Backend::Copilot(_)
            | Backend::Mistral(_)
            | Backend::NearAi
            | Backend::Ollama => {},
        }
        crate::openai_compat::hex_digest(&hash.finalize())
    }
}

impl Provider {
    pub(super) fn check_history(&self, messages: &[ChatMessage]) -> Result<()> {
        for message in messages {
            let ChatMessage::Assistant { tool_calls, .. } = message else {
                continue;
            };
            for call in tool_calls {
                let Some(meta) = call.metadata.as_ref() else {
                    continue;
                };
                if (meta.contains_key(SCOPE)
                    || meta.contains_key(BLOCKS)
                    || meta.contains_key(REASONING))
                    && meta.get(SCOPE).and_then(Value::as_str) != Some(self.scope.as_str())
                {
                    return Err(Error::InvalidRequest(
                        "private tool history belongs to a different destination".into(),
                    ));
                }
            }
        }
        Ok(())
    }

    pub(super) fn bind_call(&self, metadata: &mut Metadata) {
        metadata
            .get_or_insert_default()
            .insert(SCOPE.into(), Value::String(self.scope.clone()));
    }
}

pub(crate) fn mark_reasoning(metadata: &mut Metadata) {
    metadata
        .get_or_insert_default()
        .insert(REASONING.into(), Value::Bool(true));
}

pub(super) fn replays_reasoning(message: &ChatMessage) -> bool {
    let ChatMessage::Assistant { tool_calls, .. } = message else {
        return false;
    };
    tool_calls.iter().any(|call| {
        call.metadata
            .as_ref()
            .is_some_and(|meta| meta.get(REASONING) == Some(&Value::Bool(true)))
    })
}

// Reconstruct only known fields, both at capture and before sending. A
// persisted metadata object must never inject extra messages or tool calls.
fn project(protocol: Protocol, block: &Value) -> Option<Value> {
    let nonempty = |key: &str| block[key].as_str().filter(|s| !s.is_empty());
    match (protocol, block["type"].as_str()?) {
        (Protocol::Anthropic, "thinking") => Some(json!({
            "type":"thinking", "thinking":block["thinking"].as_str()?,
            "signature":nonempty("signature")?,
        })),
        (Protocol::Anthropic, "redacted_thinking") => Some(json!({
            "type":"redacted_thinking","data":nonempty("data")?,
        })),
        (Protocol::Responses, "reasoning") => {
            let mut item = json!({"type":"reasoning","encrypted_content":nonempty("encrypted_content")?,"summary":[]});
            if let Some(id) = nonempty("id") {
                item["id"] = json!(id);
            }
            if let Some(parts) = block["summary"].as_array() {
                item["summary"] = Value::Array(
                    parts
                        .iter()
                        .filter_map(|part| {
                            let text = part["text"].as_str()?;
                            Some(json!({"type":"summary_text","text":text}))
                        })
                        .collect(),
                );
            }
            Some(item)
        },
        _ => None,
    }
}

#[derive(Default)]
pub(super) struct Blocks {
    blocks: Vec<Value>,
    bytes: usize,
}

impl Blocks {
    pub(super) fn push(&mut self, protocol: Protocol, block: &Value) -> Result<()> {
        let Some(item) = project(protocol, block) else {
            // Unsigned display-only thinking is valid on compatible APIs.
            if (block["type"] == "reasoning" && !block["encrypted_content"].is_null())
                || (block["type"] == "thinking" && !block["signature"].is_null())
                || block["type"] == "redacted_thinking"
            {
                return Err(Error::Protocol("invalid reasoning history".into()));
            }
            return Ok(());
        };
        self.bytes = self.bytes.saturating_add(item.to_string().len());
        if self.bytes > 8 * 1024 * 1024 || self.blocks.len() >= 1024 {
            return Err(Error::Protocol("reasoning history too large".into()));
        }
        self.blocks.push(item);
        Ok(())
    }

    pub(super) fn take(&mut self) -> Metadata {
        if self.blocks.is_empty() {
            return None;
        }
        let mut meta = Map::new();
        meta.insert(
            BLOCKS.into(),
            Value::Array(std::mem::take(&mut self.blocks)),
        );
        Some(meta)
    }
}

pub(super) fn capture(protocol: Protocol, body: &Value, calls: &mut [ToolCall]) -> Result<()> {
    let Some(first) = calls.first_mut() else {
        return Ok(());
    };
    let (items, call_kind) = match protocol {
        Protocol::ChatCompletions => {
            if body["choices"][0]["message"]["reasoning_content"]
                .as_str()
                .is_some_and(|s| !s.is_empty())
            {
                mark_reasoning(&mut first.metadata);
            }
            return Ok(());
        },
        Protocol::Responses => (&body["output"], "function_call"),
        Protocol::Anthropic => (&body["content"], "tool_use"),
    };
    let mut blocks = Blocks::default();
    let mut calls = calls.iter_mut();
    for block in items.as_array().into_iter().flatten() {
        if block["type"] == call_kind {
            let call = calls
                .next()
                .ok_or_else(|| Error::Protocol("invalid tool history".into()))?;
            call.metadata = blocks.take();
            continue;
        }
        blocks.push(protocol, block)?;
    }
    Ok(())
}

pub(crate) fn blocks(protocol: Protocol, call: &ToolCall) -> Vec<Value> {
    call.metadata
        .as_ref()
        .and_then(|meta| meta.get(BLOCKS))
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|block| project(protocol, block))
        .collect()
}
