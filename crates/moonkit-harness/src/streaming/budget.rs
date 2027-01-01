//! The transport bounds individual frames. Account for everything retained
//! across frames too, including completed calls waiting for the final Done.
use {
    moonkit_llm::{Error, Result, StreamEvent},
    serde_json::Value,
};

const MIB: usize = 1024 * 1024;

pub(super) struct Budget {
    text: usize,
    tools: usize,
    arguments: usize,
    headers: usize,
}

impl Budget {
    pub fn new() -> Self {
        Self {
            text: 16 * MIB,
            tools: super::MAX_TOOL_CALLS,
            arguments: 8 * MIB,
            headers: 8 * MIB,
        }
    }

    pub fn accept(&mut self, event: &StreamEvent) -> Result<()> {
        match event {
            StreamEvent::Delta(text) | StreamEvent::ReasoningDelta(text) => {
                charge(&mut self.text, text.len())
            },
            StreamEvent::ToolCallStart {
                id, name, metadata, ..
            } => {
                charge(&mut self.tools, 1)?;
                charge(&mut self.headers, id.len())?;
                charge(&mut self.headers, name.len())?;
                if let Some(metadata) = metadata {
                    for (key, value) in metadata {
                        charge(&mut self.headers, key.len())?;
                        charge_value(&mut self.headers, value, 128)?;
                    }
                }
                Ok(())
            },
            StreamEvent::ToolCallArgumentsDelta { delta, .. } => {
                charge(&mut self.arguments, delta.len())
            },
            StreamEvent::ToolCallComplete { .. }
            | StreamEvent::ProviderRaw(_)
            | StreamEvent::Done(_)
            | StreamEvent::Error(_) => Ok(()),
        }
    }
}

pub(crate) fn charge(remaining: &mut usize, bytes: usize) -> Result<()> {
    *remaining = remaining
        .checked_sub(bytes)
        .ok_or_else(|| Error::Protocol("response byte or count limit exceeded".into()))?;
    Ok(())
}

// Count nested values without allocating a second serialization of opaque,
// potentially sensitive metadata. Bound even arrays of empty values.
pub(crate) fn charge_value(remaining: &mut usize, value: &Value, depth: u8) -> Result<()> {
    let depth = depth
        .checked_sub(1)
        .ok_or_else(|| Error::Protocol("tool value too deep".into()))?;
    charge(remaining, size_of::<Value>())?;
    match value {
        Value::String(text) => charge(remaining, text.len())?,
        Value::Array(items) => {
            for item in items {
                charge_value(remaining, item, depth)?;
            }
        },
        Value::Object(items) => {
            for (key, item) in items {
                charge(remaining, key.len())?;
                charge_value(remaining, item, depth)?;
            }
        },
        Value::Null | Value::Bool(_) | Value::Number(_) => {},
    }
    Ok(())
}
