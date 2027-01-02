//! Skip serialization only if even a worst-case encoding fits below
//! *both* thresholds. A failed bound never causes a compaction decision.
use {
    moonkit_llm::{ChatMessage, UserContent},
    serde_json::Value,
    std::num::Saturating as Size,
};

pub(super) fn fits(messages: &[ChatMessage], schemas: &[Value], mut remaining: usize) -> bool {
    for message in messages {
        let Some(bytes) = message_bytes(message) else {
            return false;
        };
        let Some(left) = remaining.checked_sub(bytes.0.div_ceil(4)) else {
            return false;
        };
        remaining = left;
    }
    for schema in schemas {
        let Some(left) = remaining.checked_sub(json_bytes(schema).0.div_ceil(4)) else {
            return false;
        };
        remaining = left;
    }
    true
}

// JSON escapes at most six bytes per input byte (NUL becomes \u0000).
fn escaped(text: &str) -> Size<usize> {
    Size(text.len()) * Size(6)
}

fn json_bytes(value: &Value) -> Size<usize> {
    match value {
        Value::Null | Value::Bool(_) => Size(5),
        Value::Number(n) => Size(n.to_string().len()),
        Value::String(s) => Size(2) + escaped(s),
        // Include a comma even for the last element.
        Value::Array(items) => items
            .iter()
            .fold(Size(2), |n, v| n + Size(1) + json_bytes(v)),
        Value::Object(map) => map.iter().fold(Size(2), |n, (k, v)| {
            n + Size(4) + escaped(k) + json_bytes(v)
        }),
    }
}

// A tighter upper bound for long text. Quote and backslash need one
// extra byte. Any ASCII control character needs at most five more.
fn text_bytes(text: &str) -> Size<usize> {
    if text.len() < 128 {
        return escaped(text);
    }
    let escapes = text
        .as_bytes()
        .iter()
        .filter(|&&b| b < 32 || b == b'"' || b == b'\\')
        .count();
    Size(text.len()) + Size(escapes) * Size(5)
}

fn message_bytes(message: &ChatMessage) -> Option<Size<usize>> {
    // Each OpenAI message envelope fits in 128 bytes including a possible
    // sanitized 64-byte sender name. Defer images and provider metadata to
    // the canonical estimator.
    let mut bytes = Size(128);
    match message {
        ChatMessage::System { content }
        | ChatMessage::User {
            content: UserContent::Text(content),
            ..
        } => bytes += text_bytes(content),
        ChatMessage::Tool {
            tool_call_id,
            content,
        } => bytes += escaped(tool_call_id) + text_bytes(content),
        ChatMessage::Assistant {
            content,
            tool_calls,
            ..
        } => {
            bytes += text_bytes(content.as_deref().unwrap_or_default());
            for call in tool_calls {
                if call.metadata.is_some() {
                    return None;
                }
                // The function envelope (including its comma) fits in 128.
                // Arguments are encoded as a JSON string. The inner JSON
                // has no raw controls, so a second pass at most doubles it.
                bytes += Size(128)
                    + escaped(&call.id)
                    + escaped(&call.name)
                    + Size(2) * json_bytes(&call.arguments);
            }
        },
        ChatMessage::User {
            content: UserContent::Multimodal(_),
            ..
        } => return None,
    }
    Some(bytes)
}
