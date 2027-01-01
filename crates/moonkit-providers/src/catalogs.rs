//! Static fallback model lists, in provider order.
/// Known Anthropic Claude models (model_id, display_name).
/// Current models listed first, then legacy models.
pub const ANTHROPIC_MODELS: &[(&str, &str)] = &[
    // Anthropic currently documents Claude 4.6 using alias IDs rather than
    // dated snapshot IDs. Register the documented aliases instead of
    // inventing snapshot suffixes that the API rejects.
    ("claude-opus-4-6", "Claude Opus 4.6"),
    ("claude-sonnet-4-6", "Claude Sonnet 4.6"),
    ("claude-opus-4-5-20251101", "Claude Opus 4.5"),
    ("claude-sonnet-4-5-20250929", "Claude Sonnet 4.5"),
    ("claude-haiku-4-5-20251001", "Claude Haiku 4.5"),
    ("claude-opus-4-1-20250805", "Claude Opus 4.1"),
    ("claude-sonnet-4-20250514", "Claude Sonnet 4"),
    ("claude-opus-4-20250514", "Claude Opus 4"),
    ("claude-3-7-sonnet-20250219", "Claude 3.7 Sonnet"),
    ("claude-3-haiku-20240307", "Claude 3 Haiku"),
];

/// Known Mistral models.
pub const MISTRAL_MODELS: &[(&str, &str)] = &[
    ("mistral-large-latest", "Mistral Large"),
    ("codestral-latest", "Codestral"),
];

/// Known Cerebras models.
pub const CEREBRAS_MODELS: &[(&str, &str)] =
    &[("llama-4-scout-17b-16e-instruct", "Llama 4 Scout (Cerebras)")];

/// Known MiniMax models.
/// See: <https://platform.minimax.io/docs/api-reference/text-openai-api>
pub const MINIMAX_MODELS: &[(&str, &str)] = &[
    ("MiniMax-M3.1-Flash", "MiniMax M3.1 Flash"),
    ("MiniMax-M3", "MiniMax M3"),
];

/// Known Z.AI (Zhipu) models.
/// See: <https://docs.z.ai/api-reference/llm/chat-completion>
pub const ZAI_MODELS: &[(&str, &str)] = &[
    ("glm-5.3", "GLM-5.3"),
    ("glm-5.3-flash", "GLM-5.3 Flash"),
    ("glm-5.3-flashx", "GLM-5.3 FlashX"),
    ("glm-5.2", "GLM-5.2"),
    ("glm-5", "GLM-5"),
    ("glm-4.7", "GLM-4.7"),
    ("glm-4.7-flash", "GLM-4.7 Flash"),
    ("glm-4.7-flashx", "GLM-4.7 FlashX"),
    ("glm-4.6", "GLM-4.6"),
    ("glm-4.6v", "GLM-4.6V (Vision)"),
    ("glm-4.6v-flash", "GLM-4.6V Flash"),
    ("glm-4.5", "GLM-4.5"),
    ("glm-4.5-air", "GLM-4.5 Air"),
    ("glm-4.5-airx", "GLM-4.5 AirX"),
    ("glm-4.5-flash", "GLM-4.5 Flash"),
    ("glm-4.5v", "GLM-4.5V (Vision)"),
    ("glm-4-32b-0414-128k", "GLM-4 32B 128K"),
];

/// Known Fireworks models.
/// Kimi K2.6 is on-demand only; Kimi K3 is the serverless replacement.
/// See: <https://fireworks.ai/models/fireworks/kimi-k3>
pub const FIREWORKS_MODELS: &[(&str, &str)] = &[
    ("accounts/fireworks/models/kimi-k3", "Kimi K3"),
    ("accounts/fireworks/models/gpt-oss-120b", "GPT OSS 120B"),
];

/// Known Alibaba Cloud Coding Plan models.
/// See: <https://www.alibabacloud.com/help/en/model-studio/coding-plan>
pub const ALIBABA_CODING_MODELS: &[(&str, &str)] = &[
    ("qwen3.6-plus", "Qwen 3.6 Plus"),
    ("kimi-k2.5", "Kimi K2.5"),
    ("glm-5", "GLM-5"),
    ("MiniMax-M2.5", "MiniMax M2.5"),
    ("qwen3.5-plus", "Qwen 3.5 Plus"),
    ("qwen3-max-2026-01-23", "Qwen3 Max"),
    ("qwen3-coder-next", "Qwen3 Coder Next"),
    ("qwen3-coder-plus", "Qwen3 Coder Plus"),
    ("glm-4.7", "GLM-4.7"),
];

/// Known DeepInfra models.
/// See: <https://deepinfra.com/models>
pub const DEEPINFRA_MODELS: &[(&str, &str)] = &[
    (
        "meta-llama/Llama-4-Maverick-17B-128E-Instruct",
        "Llama 4 Maverick",
    ),
    ("meta-llama/Llama-4-Scout-17B-16E-Instruct", "Llama 4 Scout"),
    ("deepseek-ai/DeepSeek-V3", "DeepSeek V3"),
    ("deepseek-ai/DeepSeek-R1", "DeepSeek R1"),
    ("Qwen/Qwen3-235B-A22B", "Qwen3 235B"),
    ("Qwen/Qwen3-32B", "Qwen3 32B"),
    (
        "mistralai/Mistral-Small-24B-Instruct-2501",
        "Mistral Small 24B",
    ),
    ("google/gemma-3-27b-it", "Gemma 3 27B"),
];

/// Known DeepSeek models.
pub const DEEPSEEK_MODELS: &[(&str, &str)] = &[
    ("deepseek-flash", "DeepSeek Flash"),
    ("deepseek-v4-flash", "DeepSeek V4 Flash"),
    ("deepseek-v4-pro", "DeepSeek V4 Pro"),
    ("deepseek-chat", "DeepSeek Chat"),
    ("deepseek-reasoner", "DeepSeek Reasoner"),
];

/// Known Moonshot models.
pub const MOONSHOT_MODELS: &[(&str, &str)] = &[
    ("kimi-k3", "Kimi K3"),
    ("kimi-k2.7-code-highspeed", "Kimi K2.7 Code Highspeed"),
    ("kimi-k2.6", "Kimi K2.6"),
    ("kimi-k2.5", "Kimi K2.5"),
];

/// Known Google Gemini models.
/// See: <https://ai.google.dev/gemini-api/docs/models>
pub const GEMINI_MODELS: &[(&str, &str)] = &[
    ("gemini-3.1-pro-preview", "Gemini 3.1 Pro Preview"),
    ("gemini-3.1-flash-lite", "Gemini 3.1 Flash-Lite"),
    ("gemini-3-flash-preview", "Gemini 3 Flash Preview"),
    ("gemini-2.5-flash", "Gemini 2.5 Flash"),
    ("gemini-2.5-pro", "Gemini 2.5 Pro"),
];
pub const DEFAULT_CODEX_MODELS: &[(&str, &str)] = &[
    ("gpt-6.2-sol", "GPT-6.2 Sol"),
    ("gpt-6.2-astra", "GPT-6.2 Astra"),
    ("gpt-6-luna", "GPT-6 Luna"),
    ("gpt-5.6-sol", "GPT-5.6 Sol"),
    ("gpt-5.6-terra", "GPT-5.6 Terra"),
    ("gpt-5.6-luna", "GPT-5.6 Luna"),
    ("gpt-5.4", "GPT-5.4"),
    ("gpt-5.3-codex-spark", "GPT-5.3 Codex Spark"),
    ("gpt-5.3-codex", "GPT-5.3 Codex"),
    ("gpt-5.2-codex", "GPT-5.2 Codex"),
    ("gpt-5.2", "GPT-5.2"),
    ("gpt-5.1-codex-max", "GPT-5.1 Codex Max"),
    ("gpt-5.1-codex-mini", "GPT-5.1 Codex Mini"),
];

fn codex_models() -> Vec<crate::DiscoveredModel> {
    crate::catalog_to_discovered(DEFAULT_CODEX_MODELS, 3)
        .into_iter()
        .map(|model| {
            let mut capabilities = crate::ModelCapabilities::infer(&model.id);
            if let Some(context_window) =
                crate::model_capabilities::context_window_fallback_for_model(
                    crate::model_capabilities::ContextWindowFallbackScope::OpenAiCodex,
                    &model.id,
                )
            {
                capabilities.context_window = context_window;
            }
            model.with_capabilities(capabilities)
        })
        .collect()
}

pub const KIMI_CODE_MODELS: &[(&str, &str)] = &[
    ("kimi-k3", "Kimi K3"),
    ("kimi-k2.7-code-highspeed", "Kimi K2.7 Code Highspeed"),
    ("kimi-for-coding", "Kimi For Coding"),
    ("kimi-k2.6", "Kimi K2.6"),
    ("kimi-k2.5", "Kimi K2.5"),
];

/// Static fallback model catalog for when live discovery is unavailable.
///
/// Only lists the latest version of each model family; older versions are
/// discovered via the live `/zen/v1/models` endpoint. Free-tier models are
/// omitted. Model IDs match what the Zen API accepts (no `opencode/` prefix).
/// Keep in sync with `GET https://opencode.ai/zen/v1/models`.
pub const OPENCODE_ZEN_MODELS: &[(&str, &str)] = &[
    // OpenAI (Responses API)
    ("gpt-5.5", "GPT-5.5 (OpenCode Zen)"),
    ("gpt-5.5-pro", "GPT-5.5 Pro (OpenCode Zen)"),
    // Anthropic (Messages API)
    ("claude-opus-4-7", "Claude Opus 4.7 (OpenCode Zen)"),
    ("claude-sonnet-4-6", "Claude Sonnet 4.6 (OpenCode Zen)"),
    ("claude-haiku-4-5", "Claude Haiku 4.5 (OpenCode Zen)"),
    // Gemini — Zen docs show a dedicated /zen/v1/models/gemini-* endpoint,
    // but we lack a Google-native wire format. ChatCompletions works as a fallback.
    ("gemini-3.1-pro", "Gemini 3.1 Pro (OpenCode Zen)"),
    ("gemini-3-flash", "Gemini 3 Flash (OpenCode Zen)"),
    // ChatCompletions models
    ("glm-5.1", "GLM 5.1 (OpenCode Zen)"),
    ("minimax-m2.7", "MiniMax M2.7 (OpenCode Zen)"),
    ("kimi-k2.6", "Kimi K2.6 (OpenCode Zen)"),
    ("qwen3.6-plus", "Qwen 3.6 Plus (OpenCode Zen)"),
];

pub(crate) mod copilot;

/// Unverified fallback models for a built-in preset. Discovery failures,
/// especially authentication failures, must still be reported to the user.
#[must_use]
pub fn fallback_models(config_name: &str) -> Vec<crate::DiscoveredModel> {
    let models = match config_name {
        // keep-sorted start
        "alibaba-coding" => ALIBABA_CODING_MODELS,
        "anthropic" => ANTHROPIC_MODELS,
        "cerebras" => CEREBRAS_MODELS,
        "deepinfra" => DEEPINFRA_MODELS,
        "deepseek" => DEEPSEEK_MODELS,
        "fireworks" => FIREWORKS_MODELS,
        "gemini" => GEMINI_MODELS,
        "github-copilot" => return copilot::default_model_catalog(),
        "kimi-code" => KIMI_CODE_MODELS,
        "minimax" => MINIMAX_MODELS,
        "mistral" => MISTRAL_MODELS,
        "moonshot" => MOONSHOT_MODELS,
        "openai" => return crate::default_model_catalog(),
        "openai-codex" => return codex_models(),
        "opencode-zen" => OPENCODE_ZEN_MODELS,
        "zai" | "zai-code" => ZAI_MODELS,
        // keep-sorted end
        _ => return vec![],
    };
    crate::catalog_to_discovered(models, 3)
}
