/// Current GitHub Copilot model IDs. Live `/models` discovery is preferred;
/// this catalog is used when discovery is unavailable.
const COPILOT_MODELS: &[CopilotCatalogModel] = &[
    chat("gpt-4o", "GPT-4o (Copilot)"),
    chat("gpt-4.1", "GPT-4.1 (Copilot)"),
    chat("gpt-4.1-mini", "GPT-4.1 Mini (Copilot)"),
    chat("gpt-4.1-nano", "GPT-4.1 Nano (Copilot)"),
    chat("gpt-5-mini", "GPT-5 mini (Copilot)"),
    responses("gpt-5.3-codex", "GPT-5.3-Codex (Copilot)"),
    responses("gpt-5.4", "GPT-5.4 (Copilot)"),
    responses("gpt-5.4-mini", "GPT-5.4 mini (Copilot)"),
    responses("gpt-5.4-nano", "GPT-5.4 nano (Copilot)"),
    responses("gpt-5.4-pro", "GPT-5.4 Pro (Copilot)"),
    responses("gpt-5.5", "GPT-5.5 (Copilot)"),
    responses("gpt-5.6-luna", "GPT-5.6 Luna (Copilot)"),
    responses("gpt-5.6-sol", "GPT-5.6 Sol (Copilot)"),
    responses("gpt-5.6-terra", "GPT-5.6 Terra (Copilot)"),
    responses("gpt-5.2-pro", "GPT-5.2 Pro (Copilot)"),
    chat("o1", "o1 (Copilot)"),
    chat("o1-mini", "o1-mini (Copilot)"),
    chat("o3-mini", "o3-mini (Copilot)"),
    chat("claude-fable-5", "Claude Fable 5 (Copilot)"),
    chat("claude-haiku-4.5", "Claude Haiku 4.5 (Copilot)"),
    chat("claude-opus-4.5", "Claude Opus 4.5 (Copilot)"),
    chat("claude-opus-4.6", "Claude Opus 4.6 (Copilot)"),
    chat("claude-opus-4.7", "Claude Opus 4.7 (Copilot)"),
    chat("claude-opus-4.8", "Claude Opus 4.8 (Copilot)"),
    chat("claude-sonnet-4", "Claude Sonnet 4 (Copilot)"),
    chat("claude-sonnet-4.5", "Claude Sonnet 4.5 (Copilot)"),
    chat("claude-sonnet-4.6", "Claude Sonnet 4.6 (Copilot)"),
    chat("claude-sonnet-5", "Claude Sonnet 5 (Copilot)"),
    chat("gemini-2.0-flash", "Gemini 2.0 Flash (Copilot)"),
    chat("gemini-2.5-pro", "Gemini 2.5 Pro (Copilot)"),
    chat("gemini-3-flash-preview", "Gemini 3 Flash (Copilot)"),
    chat("gemini-3.1-pro-preview", "Gemini 3.1 Pro (Copilot)"),
    chat("gemini-3.5-flash", "Gemini 3.5 Flash (Copilot)"),
    chat("mai-code-1-flash-picker", "MAI-Code-1-Flash (Copilot)"),
    chat("raptor-mini", "Raptor mini (Copilot)"),
    chat("kimi-k2.7-code", "Kimi K2.7 Code (Copilot)"),
];

struct CopilotCatalogModel {
    id: &'static str,
    display_name: &'static str,
    requires_responses_api: bool,
}

const fn chat(id: &'static str, display_name: &'static str) -> CopilotCatalogModel {
    CopilotCatalogModel {
        id,
        display_name,
        requires_responses_api: false,
    }
}

const fn responses(id: &'static str, display_name: &'static str) -> CopilotCatalogModel {
    CopilotCatalogModel {
        id,
        display_name,
        requires_responses_api: true,
    }
}

pub(super) fn default_model_catalog() -> Vec<crate::DiscoveredModel> {
    COPILOT_MODELS
        .iter()
        .enumerate()
        .map(|(index, model)| {
            let mut capabilities = crate::ModelCapabilities::infer(model.id);
            capabilities.requires_responses_api = model.requires_responses_api;
            if let Some(context_window) =
                crate::model_capabilities::context_window_fallback_for_model(
                    crate::model_capabilities::ContextWindowFallbackScope::GitHubCopilot,
                    model.id,
                )
            {
                capabilities.context_window = context_window;
            }
            crate::DiscoveredModel::new(model.id, model.display_name)
                .with_recommended(index < 3)
                .with_capabilities(capabilities)
        })
        .collect()
}

#[cfg(feature = "http")]
pub(crate) fn requires_responses(id: &str) -> bool {
    COPILOT_MODELS
        .iter()
        .any(|m| m.id == id && m.requires_responses_api)
}

#[cfg(test)]
#[allow(clippy::panic)]
mod tests;
