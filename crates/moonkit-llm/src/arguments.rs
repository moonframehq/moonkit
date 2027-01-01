use crate::{ToolCallArgumentDiagnostic, ToolCallArgumentSource};

/// Decode tool-call arguments from provider or persisted JSON.
///
/// OpenAI-style APIs typically encode `arguments` as a JSON string, while some
/// compatible backends return native JSON directly. Preserve the native shape
/// when it is already structured and only parse when the payload is a string.
#[must_use]
pub fn decode_tool_call_arguments(arguments: Option<&serde_json::Value>) -> serde_json::Value {
    decode_tool_call_arguments_with_diagnostic(arguments).arguments
}

/// Decoded JSON and any repair or parsing diagnostics.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DecodedToolCallArguments {
    pub arguments: serde_json::Value,
    pub diagnostic: Option<ToolCallArgumentDiagnostic>,
}

/// Decode tool-call arguments while preserving raw-provider diagnostics.
///
/// Invalid strings still decode to `{}` so the existing runner validation can
/// reject the call against the tool schema, but callers can now distinguish
/// empty, malformed, repaired, and genuinely object-shaped arguments.
#[must_use]
pub fn decode_tool_call_arguments_with_diagnostic(
    arguments: Option<&serde_json::Value>,
) -> DecodedToolCallArguments {
    match arguments {
        Some(serde_json::Value::String(raw)) => decode_tool_call_arguments_from_str(raw),
        Some(serde_json::Value::Null) | None => DecodedToolCallArguments {
            arguments: serde_json::Value::Object(Default::default()),
            diagnostic: Some(ToolCallArgumentDiagnostic {
                source: ToolCallArgumentSource::NullOrMissing,
                raw_len: None,
                raw_preview: None,
                parse_error: None,
            }),
        },
        Some(value) => DecodedToolCallArguments {
            arguments: value.clone(),
            diagnostic: None,
        },
    }
}

/// Decode an OpenAI-style function-call argument string.
#[must_use]
pub fn decode_tool_call_arguments_from_str(raw: &str) -> DecodedToolCallArguments {
    if raw.trim().is_empty() {
        return DecodedToolCallArguments {
            arguments: serde_json::Value::Object(Default::default()),
            diagnostic: Some(ToolCallArgumentDiagnostic {
                source: ToolCallArgumentSource::EmptyString,
                raw_len: Some(raw.len()),
                raw_preview: Some(raw_argument_preview(raw)),
                parse_error: None,
            }),
        };
    }

    match serde_json::from_str(raw) {
        Ok(arguments) => DecodedToolCallArguments {
            arguments,
            diagnostic: None,
        },
        Err(error) => {
            let repaired = crate::json_repair::repair_invalid_json(raw);
            let source = if repaired.is_some() {
                ToolCallArgumentSource::RepairedString
            } else {
                ToolCallArgumentSource::MalformedString
            };
            DecodedToolCallArguments {
                arguments: repaired
                    .unwrap_or_else(|| serde_json::Value::Object(Default::default())),
                diagnostic: Some(ToolCallArgumentDiagnostic {
                    source,
                    raw_len: Some(raw.len()),
                    raw_preview: Some(raw_argument_preview(raw)),
                    parse_error: Some(error.to_string()),
                }),
            }
        },
    }
}

fn raw_argument_preview(raw: &str) -> String {
    const MAX_PREVIEW_CHARS: usize = 160;
    let mut chars = raw.chars();
    let mut preview: String = chars.by_ref().take(MAX_PREVIEW_CHARS).collect();
    if chars.next().is_some() {
        preview.push_str("...");
    }
    preview
}
