//! The ACP messages every translator sends the session.

use {acp::v1 as wire, serde_json::Value};

use super::Out;

/// A `session/update` for `session`.
pub(crate) fn update(session: &str, update: wire::SessionUpdate) -> Out {
    let notification = wire::SessionNotification::new(session.to_owned(), update);
    Out {
        method: "session/update".to_owned(),
        params: serde_json::to_value(notification).unwrap_or(Value::Null),
    }
}
pub(crate) fn chunk(session: &str, thought: bool, text: &str, message: Option<&str>) -> Out {
    let chunk = wire::ContentChunk::new(wire::ContentBlock::Text(wire::TextContent::new(text)))
        .message_id(message.map(wire::MessageId::new));
    update(
        session,
        if thought {
            wire::SessionUpdate::AgentThoughtChunk(chunk)
        } else {
            wire::SessionUpdate::AgentMessageChunk(chunk)
        },
    )
}

/// Something the session should say, such as a harness's warning.
pub(crate) fn notice(
    session: &str,
    severity: wire::NoticeSeverity,
    text: impl Into<String>,
) -> Out {
    update(
        session,
        wire::SessionUpdate::Notice(wire::Notice::new(severity, text)),
    )
}

pub(crate) fn to_value(value: &impl serde::Serialize) -> Result<Value, wire::Error> {
    serde_json::to_value(value).map_err(|_| wire::Error::internal_error())
}

pub(crate) fn failure(message: impl Into<String>) -> wire::Error {
    wire::Error::new(-32603, message)
}
/// A text block of tool call content.
pub(crate) fn text(text: &str) -> wire::ToolCallContent {
    wire::ToolCallContent::Content(wire::Content::new(wire::ContentBlock::Text(
        wire::TextContent::new(text),
    )))
}

/// The capabilities every translator offers: pictures and files in prompts,
/// continuing a session, and steering a running turn.
pub(crate) fn initialized() -> Result<Value, wire::Error> {
    let mut meta = serde_json::Map::new();
    meta.insert(super::steer::CAPABILITY.to_owned(), Value::Bool(true));
    let capabilities = wire::AgentCapabilities::new()
        .meta(meta)
        .load_session(true)
        .prompt_capabilities(
            wire::PromptCapabilities::new()
                .image(true)
                .embedded_context(true),
        );
    to_value(
        &wire::InitializeResponse::new(acp::ProtocolVersion::V1).agent_capabilities(capabilities),
    )
}

/// A select setting, for a model or a reasoning level.
pub(crate) fn select(
    id: &str,
    name: &str,
    category: wire::SessionConfigOptionCategory,
    current: &str,
    choices: impl IntoIterator<Item = (String, String, Option<String>)>,
) -> wire::SessionConfigOption {
    let choices: Vec<_> = choices
        .into_iter()
        .map(|(value, name, description)| {
            wire::SessionConfigSelectOption::new(value, name).description(description)
        })
        .collect();
    wire::SessionConfigOption::select(id.to_owned(), name, current.to_owned(), choices)
        .category(Some(category))
}

/// The answer to `session/new` or `session/load`: the session, its modes,
/// and its settings.
pub(crate) fn opened(
    session: &str,
    modes: Option<wire::SessionModeState>,
    options: &[wire::SessionConfigOption],
) -> Result<Value, wire::Error> {
    let mut response = to_value(&wire::NewSessionResponse::new(session.to_owned()).modes(modes))?;
    if let Value::Object(fields) = &mut response {
        fields.insert(
            "configOptions".to_owned(),
            serde_json::to_value(options).unwrap_or(Value::Null),
        );
    }
    Ok(response)
}

/// The value id a `session/set_config_option` sets: its setting and value.
pub(crate) fn chosen(params: Value) -> Option<(String, String)> {
    let request = serde_json::from_value::<wire::SetSessionConfigOptionRequest>(params).ok()?;
    let wire::SessionConfigOptionValue::ValueId { value } = request.value else {
        return None;
    };
    Some((request.config_id.0.to_string(), value.0.to_string()))
}

/// The option the session chose for a permission request, if it chose one.
pub(crate) fn selected(result: &Result<Value, wire::Error>) -> Option<String> {
    let value = result.as_ref().ok()?;
    let response = serde_json::from_value::<wire::RequestPermissionResponse>(value.clone()).ok()?;
    if let wire::RequestPermissionOutcome::Selected(selected) = response.outcome {
        Some(selected.option_id.0.to_string())
    } else {
        None
    }
}

/// A `file://` URI's path, or the URI itself.
pub(crate) fn file_path(uri: &str) -> String {
    url::Url::parse(uri)
        .ok()
        .and_then(|url| url.to_file_path().ok())
        .map_or_else(|| uri.to_owned(), |path| path.display().to_string())
}

/// A file the user attached, as text the model reads.
pub(crate) fn embedded_file(uri: &str, text: &str) -> String {
    format!("<file path=\"{}\">\n{text}\n</file>", file_path(uri))
}
/// The `_meta` key that marks a request or option only a person may answer.
pub(crate) const MANUAL: &str = "herdr.manual";
/// `option`, marked so auto-accepting never chooses it: an answer to a
/// question, an extension's dialog, or a broader grant than one call.
/// Other ACP clients still see its kind.
pub(crate) fn manual(option: wire::PermissionOption) -> wire::PermissionOption {
    let mut meta = serde_json::Map::new();
    meta.insert(MANUAL.to_owned(), Value::Bool(true));
    option.meta(Some(meta))
}
