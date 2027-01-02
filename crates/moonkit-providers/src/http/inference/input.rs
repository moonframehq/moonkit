//! Write ordinary Responses messages directly into the HTTP request.
//! Reuse the general converter for images, tool calls and replay metadata.
use {
    moonkit_llm::{ChatMessage, UserContent},
    serde::{
        Serialize, Serializer,
        ser::{SerializeMap, SerializeSeq},
    },
    serde_json::Value,
};

// Keep the allocation for the usually much longer history. The normal
// request builder still decides where to place the system instructions.
pub(super) fn separate_instructions(
    mut messages: Vec<ChatMessage>,
) -> (Vec<ChatMessage>, Vec<ChatMessage>) {
    let instructions = messages
        .extract_if(.., |message| matches!(message, ChatMessage::System { .. }))
        .collect();
    (instructions, messages)
}

pub(super) struct Body<'a> {
    pub fields: &'a Value,
    pub history: &'a [ChatMessage],
    pub tools: Option<&'a [Value]>,
}

impl Serialize for Body<'_> {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        if self.history.is_empty() && self.tools.is_none() {
            return self.fields.serialize(serializer);
        }
        let fields = self
            .fields
            .as_object()
            .ok_or_else(|| serde::ser::Error::custom("invalid request body"))?;
        let prefix = fields
            .get("input")
            .and_then(Value::as_array)
            .ok_or_else(|| serde::ser::Error::custom("missing Responses input array"))?;
        if self.tools.is_some() && fields.get("tools") != Some(&Value::Null) {
            return Err(serde::ser::Error::custom("missing Responses tools slot"));
        }
        let mut map = serializer.serialize_map(Some(fields.len()))?;
        for (key, value) in fields {
            if key == "tools"
                && let Some(tools) = self.tools
            {
                map.serialize_entry(key, tools)?;
                continue;
            }
            if key == "input" {
                map.serialize_entry(key, &Input {
                    prefix,
                    history: self.history,
                })?;
                continue;
            }
            map.serialize_entry(key, value)?;
        }
        map.end()
    }
}

struct Input<'a> {
    prefix: &'a [Value],
    history: &'a [ChatMessage],
}

#[derive(Serialize)]
struct Text<'a> {
    #[serde(rename = "type")]
    kind: &'static str,
    text: &'a str,
}

#[derive(Serialize)]
struct Message<'a> {
    #[serde(rename = "type", skip_serializing_if = "Option::is_none")]
    kind: Option<&'static str>,
    role: &'static str,
    content: [Text<'a>; 1],
}

impl Serialize for Input<'_> {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let mut seq = serializer.serialize_seq(None)?;
        for item in self.prefix {
            seq.serialize_element(item)?;
        }
        for message in self.history {
            match message {
                ChatMessage::User {
                    content: UserContent::Text(text),
                    ..
                } => seq.serialize_element(&Message {
                    kind: None,
                    role: "user",
                    content: [Text {
                        kind: "input_text",
                        text,
                    }],
                })?,
                ChatMessage::Assistant {
                    content,
                    tool_calls,
                    ..
                } if tool_calls.is_empty() => seq.serialize_element(&Message {
                    kind: Some("message"),
                    role: "assistant",
                    content: [Text {
                        kind: "output_text",
                        text: content.as_deref().unwrap_or_default(),
                    }],
                })?,
                ChatMessage::System { .. }
                | ChatMessage::User {
                    content: UserContent::Multimodal(_),
                    ..
                }
                | ChatMessage::Assistant { .. }
                | ChatMessage::Tool { .. } => {
                    for item in
                        crate::openai_compat::to_responses_input(std::slice::from_ref(message))
                    {
                        seq.serialize_element(&item)?;
                    }
                },
            }
        }
        seq.end()
    }
}

#[cfg(test)]
mod tests;
