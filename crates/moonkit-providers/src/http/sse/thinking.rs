//! Anthropic signatures cover the exact original thinking bytes. Never
//! reconstruct them from displayed reasoning, which the host may normalize.
use {
    super::super::{Protocol, replay::Blocks},
    moonkit_llm::{Error, Result},
    serde_json::{Value, json},
};

#[derive(Default)]
pub(super) struct Thinking {
    open: Option<Pending>,
    pub(super) blocks: Blocks,
}

struct Pending {
    index: usize,
    text: String,
    signature: String,
}

fn invalid() -> Error {
    Error::Protocol("invalid thinking block".into())
}

impl Thinking {
    pub(super) fn observe(&mut self, event: &Value, index: usize) -> Result<()> {
        let content = &event["content_block"];
        let delta = &event["delta"];
        match event["type"].as_str() {
            Some("content_block_start") => {
                if self.open.is_some() {
                    return Err(invalid());
                }
                match content["type"].as_str() {
                    Some("thinking") => {
                        let field = |key: &str| match content.get(key) {
                            None => Ok(String::new()),
                            Some(v) => v.as_str().map(str::to_owned).ok_or_else(invalid),
                        };
                        self.open = Some(Pending {
                            index,
                            text: field("thinking")?,
                            signature: field("signature")?,
                        });
                    },
                    Some("redacted_thinking") => {
                        if content["data"].as_str().is_none_or(str::is_empty) {
                            return Err(invalid());
                        }
                        self.blocks.push(Protocol::Anthropic, content)?;
                    },
                    _ => {},
                }
            },
            Some("content_block_delta") => {
                let Some(pending) = self.open.as_mut() else {
                    // Some compatible servers send standalone text deltas.
                    if delta["type"] == "signature_delta" {
                        return Err(invalid());
                    }
                    return Ok(());
                };
                if pending.index != index {
                    return Err(invalid());
                }
                match delta["type"].as_str() {
                    Some("thinking_delta") if pending.signature.is_empty() => {
                        pending
                            .text
                            .push_str(delta["thinking"].as_str().ok_or_else(invalid)?);
                    },
                    Some("signature_delta") => {
                        pending.signature.push_str(
                            delta["signature"]
                                .as_str()
                                .filter(|s| !s.is_empty())
                                .ok_or_else(invalid)?,
                        );
                    },
                    _ => return Err(invalid()),
                }
                if pending.text.len() + pending.signature.len() > super::MAX_EVENT_BYTES {
                    return Err(invalid());
                }
            },
            Some("content_block_stop") => {
                if let Some(block) = self.open.take() {
                    if block.index != index {
                        return Err(invalid());
                    }
                    if !block.signature.is_empty() {
                        self.blocks.push(Protocol::Anthropic,&json!({"type":"thinking","thinking":block.text,"signature":block.signature}))?;
                    }
                }
            },
            Some("message_stop") if self.open.is_some() => return Err(Error::UnexpectedEof),
            _ => {},
        }
        Ok(())
    }
}
