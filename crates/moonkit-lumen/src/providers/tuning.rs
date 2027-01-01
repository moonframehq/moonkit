//! Apply the same model, wire and tool settings to a probe and a chat.
use {
    super::error::{Error, Result},
    crate::protocol::{Model, Tuning},
    moonkit_llm::{ProviderStreamTransport, WireApi},
    moonkit_providers::{Endpoint, ModelCapabilities, Provider},
};

pub(super) fn validate(kind: &str, tuning: &Tuning) -> Result<()> {
    if let Some(window) = tuning.context_window
        && (!(1..=10_000_000).contains(&window) || kind == "github-copilot")
    {
        return Err(Error::Invalid);
    }
    if tuning.wire_api.is_some() && kind != "custom" {
        return Err(Error::Invalid);
    }
    if matches!(
        tuning.stream_transport,
        Some(ProviderStreamTransport::Websocket | ProviderStreamTransport::Auto)
    ) && (kind != "custom" || tuning.wire_api != Some(WireApi::Responses))
    {
        // The socket backend requires Compatible + Responses.
        return Err(Error::Invalid);
    }
    Ok(())
}

pub(super) fn provider(endpoint: &Endpoint, kind: &str, model: &Model) -> Result<Provider> {
    let tuning = &model.tuning;
    validate(kind, tuning)?;
    let mut provider = match tuning.wire_api {
        Some(wire) => endpoint.clone().with_protocol(wire.into()).model(&model.id),
        None => endpoint.model(&model.id),
    };
    if let Some(transport) = tuning.stream_transport {
        provider = provider.with_stream_transport(transport);
    }
    // Copilot's preset controls Responses routing through its capabilities.
    if let Some(window) = tuning.context_window.or(model.advertised_context)
        && kind != "github-copilot"
    {
        let mut caps = ModelCapabilities::infer(&model.id);
        caps.context_window = window;
        provider = provider.with_capabilities(caps);
    }
    if let Some(reasoning) = model.reasoning {
        provider = provider.with_effort(reasoning);
    }
    if let Some(mode) = tuning.tool_mode {
        provider = provider.with_tool_mode(mode);
    }
    if let Some(strict) = tuning.strict_tools {
        provider = provider.with_strict_tools(strict);
    }
    if let Some(cache) = tuning.cache_retention {
        provider = provider.with_cache_retention(cache);
    }
    Ok(provider)
}
