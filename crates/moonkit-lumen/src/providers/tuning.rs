//! Apply the same model, wire and tool settings to a probe and a chat.
use {
    super::error::{Error, Result},
    crate::protocol::{Model, Tuning},
    moonkit_llm::{CacheRetention, ProviderStreamTransport, ReasoningEffort, ToolMode, WireApi},
    moonkit_providers::{Endpoint, ModelCapabilities, Provider},
    serde::{Deserialize, de::value::StrDeserializer},
};

fn parse<'a, T: Deserialize<'a>>(input: &'a str) -> Result<T> {
    T::deserialize(StrDeserializer::<serde::de::value::Error>::new(input))
        .map_err(|_| Error::Invalid)
}

pub(super) fn validate(kind: &str, tuning: &Tuning) -> Result<()> {
    if let Some(window) = tuning.context_window
        && (!(1..=10_000_000).contains(&window) || kind == "github-copilot")
    {
        return Err(Error::Invalid);
    }
    if let Some(wire) = tuning.wire_api.as_deref() {
        if kind != "custom" {
            return Err(Error::Invalid);
        }
        parse::<WireApi>(wire)?;
    }
    if let Some(transport) = tuning.stream_transport.as_deref()
        && parse::<ProviderStreamTransport>(transport)? != ProviderStreamTransport::Sse
        && (kind != "custom" || tuning.wire_api.as_deref() != Some("responses"))
    {
        // The socket backend requires Compatible + Responses, regardless
        // of inferred model capabilities or a preset's name.
        return Err(Error::Invalid);
    }
    if let Some(mode) = tuning.tool_mode.as_deref() {
        parse::<ToolMode>(mode)?;
    }
    if let Some(cache) = tuning.cache_retention.as_deref() {
        parse::<CacheRetention>(cache)?;
    }
    Ok(())
}

pub(super) fn provider(endpoint: &Endpoint, kind: &str, model: &Model) -> Result<Provider> {
    let tuning = &model.tuning;
    validate(kind, tuning)?;
    let mut provider = match tuning.wire_api.as_deref() {
        Some(wire) => endpoint
            .clone()
            .with_protocol(parse::<WireApi>(wire)?.into())
            .model(&model.id),
        None => endpoint.model(&model.id),
    };
    if let Some(transport) = tuning.stream_transport.as_deref() {
        provider = provider.with_stream_transport(parse(transport)?);
    }
    // Copilot's preset controls Responses routing through its capabilities.
    if let Some(window) = tuning.context_window.or(model.advertised_context)
        && kind != "github-copilot"
    {
        let mut caps = ModelCapabilities::infer(&model.id);
        caps.context_window = window;
        provider = provider.with_capabilities(caps);
    }
    if let Some(reasoning) = model.reasoning.as_deref() {
        provider =
            provider.with_effort(ReasoningEffort::try_from(reasoning).map_err(|_| Error::Invalid)?);
    }
    if let Some(mode) = tuning.tool_mode.as_deref() {
        provider = provider.with_tool_mode(parse(mode)?);
    }
    if let Some(strict) = tuning.strict_tools {
        provider = provider.with_strict_tools(strict);
    }
    if let Some(cache) = tuning.cache_retention.as_deref() {
        provider = provider.with_cache_retention(parse(cache)?);
    }
    Ok(provider)
}
