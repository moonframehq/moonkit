//! Model capability heuristics: context window, tool support, vision, reasoning.

use {crate::model_id::capability_model_id, moonkit_llm::ModelOverride};

/// Extract a `HashMap<String, u32>` of model ID → context window from
/// a `HashMap<String, ModelOverride>`, filtering out entries without a
/// `context_window` value.
#[must_use]
pub fn extract_cw_overrides(
    overrides: &std::collections::HashMap<String, ModelOverride>,
) -> std::collections::HashMap<String, u32> {
    overrides
        .iter()
        .filter_map(|(k, v)| v.context_window.map(|cw| (k.clone(), cw)))
        .collect()
}

/// Return the known context window size (in tokens) for a model ID.
/// Falls back to 200,000 for unknown models.
#[must_use]
pub fn context_window_for_model(model_id: &str) -> u32 {
    context_window_for_model_inner(model_id)
}

/// Return the context window size for a model ID, respecting config overrides.
///
/// A provider override takes precedence over a global override. Both use
/// normalized model IDs as keys. Use [`extract_cw_overrides`] to collect
/// the configured values before looking up multiple models.
///
/// When no config is provided, this is equivalent to [`context_window_for_model`].
#[must_use]
pub fn context_window_for_model_with_config(
    model_id: &str,
    global_overrides: &std::collections::HashMap<String, u32>,
    provider_overrides: &std::collections::HashMap<String, u32>,
) -> u32 {
    let normalized = capability_model_id(model_id);

    // 1. Provider-scoped override (highest precedence)
    if let Some(&cw) = provider_overrides.get(normalized) {
        return cw;
    }
    // 2. Global override
    if let Some(&cw) = global_overrides.get(normalized) {
        return cw;
    }
    // 3. Hardcoded heuristic
    context_window_for_model_inner(model_id)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ContextWindowFallbackScope {
    Generic,
    OpenAiCodex,
    GitHubCopilot,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ContextWindowFallback {
    Exact(&'static str, u32),
    Prefix(&'static str, u32),
}

impl ContextWindowFallback {
    fn context_window_for(self, model_id: &str) -> Option<u32> {
        match self {
            Self::Exact(id, window) => (id == model_id).then_some(window),
            Self::Prefix(prefix, window) => model_id.starts_with(prefix).then_some(window),
        }
    }
}

const GENERIC_CONTEXT_WINDOW_FALLBACKS: &[ContextWindowFallback] = &[
    ContextWindowFallback::Exact("gpt-5.6", 1_050_000),
    ContextWindowFallback::Exact("gpt-5.6-luna", 1_050_000),
    ContextWindowFallback::Exact("gpt-5.6-sol", 1_050_000),
    ContextWindowFallback::Exact("gpt-5.6-terra", 1_050_000),
    ContextWindowFallback::Prefix("codestral", 256_000),
    ContextWindowFallback::Prefix("gemini-", 1_000_000),
    ContextWindowFallback::Exact("MiniMax-M3", 1_000_000),
    ContextWindowFallback::Exact("MiniMax-M3.1-Flash", 1_000_000),
    ContextWindowFallback::Prefix("MiniMax-", 204_800),
    ContextWindowFallback::Prefix("gpt-4", 128_000),
    ContextWindowFallback::Prefix("gpt-5", 128_000),
    ContextWindowFallback::Prefix("mistral-large", 128_000),
    ContextWindowFallback::Exact("kimi-k3", 1_000_000),
    ContextWindowFallback::Prefix("kimi-k2.7-code", 256_000),
    ContextWindowFallback::Exact("kimi-k2.6", 256_000),
    ContextWindowFallback::Prefix("kimi-", 128_000),
    ContextWindowFallback::Prefix("deepseek-flash", 1_000_000),
    ContextWindowFallback::Prefix("deepseek-v4", 1_000_000),
    ContextWindowFallback::Prefix("glm-5.3", 1_000_000),
    ContextWindowFallback::Exact("glm-5.2", 1_000_000),
    ContextWindowFallback::Prefix("glm-", 128_000),
    ContextWindowFallback::Prefix("qwen3", 128_000),
    ContextWindowFallback::Prefix("o3", 200_000),
    ContextWindowFallback::Prefix("o4-mini", 200_000),
];

const OPENAI_CODEX_CONTEXT_WINDOW_FALLBACKS: &[ContextWindowFallback] = &[
    ContextWindowFallback::Exact("gpt-5.6", 372_000),
    ContextWindowFallback::Exact("gpt-5.6-luna", 372_000),
    ContextWindowFallback::Exact("gpt-5.6-sol", 372_000),
    ContextWindowFallback::Exact("gpt-5.6-terra", 372_000),
    ContextWindowFallback::Prefix("gpt-5", 200_000),
];

const GITHUB_COPILOT_CONTEXT_WINDOW_FALLBACKS: &[ContextWindowFallback] = &[
    ContextWindowFallback::Exact("claude-fable-5", 1_000_000),
    ContextWindowFallback::Exact("claude-opus-4.6", 1_000_000),
    ContextWindowFallback::Exact("claude-opus-4.7", 1_000_000),
    ContextWindowFallback::Exact("claude-opus-4.8", 1_000_000),
    ContextWindowFallback::Exact("claude-sonnet-4.6", 1_000_000),
    ContextWindowFallback::Exact("claude-sonnet-5", 1_000_000),
];

pub fn context_window_fallback_for_model(
    scope: ContextWindowFallbackScope,
    model_id: &str,
) -> Option<u32> {
    let model_id = capability_model_id(model_id);
    let scoped = match scope {
        ContextWindowFallbackScope::Generic => &[][..],
        ContextWindowFallbackScope::OpenAiCodex => OPENAI_CODEX_CONTEXT_WINDOW_FALLBACKS,
        ContextWindowFallbackScope::GitHubCopilot => GITHUB_COPILOT_CONTEXT_WINDOW_FALLBACKS,
    };
    scoped
        .iter()
        .chain(GENERIC_CONTEXT_WINDOW_FALLBACKS.iter())
        .find_map(|fallback| fallback.context_window_for(model_id))
}

/// Inner heuristic — kept private so callers go through the public wrappers.
fn context_window_for_model_inner(model_id: &str) -> u32 {
    context_window_fallback_for_model(ContextWindowFallbackScope::Generic, model_id)
        .unwrap_or(200_000)
}

/// Returns `false` for model IDs that are clearly not chat-completion models
/// (image generators, TTS, speech-to-text, embeddings, moderation, etc.).
///
/// Provider APIs like OpenAI's `/v1/models` return every model in the account.
/// Since no capability metadata is exposed we filter by well-known prefixes and
/// patterns. This is applied both at discovery time and at display time so that
/// non-chat models never appear in the UI.
pub fn is_chat_capable_model(model_id: &str) -> bool {
    let id = capability_model_id(model_id);
    const NON_CHAT_PREFIXES: &[&str] = &[
        "dall-e",
        "gpt-image",
        "chatgpt-image",
        "gpt-audio",
        "tts-",
        "whisper",
        "text-embedding",
        "claude-embedding",
        "claude-embeddings",
        "omni-moderation",
        "moderation-",
        "sora",
        // Google Gemini non-chat models
        "imagen-",
        "gemini-embedding",
        "learnlm-",
        "gemma-3n-",
        // Z.AI non-chat models
        "glm-image",
        "glm-asr",
        "glm-ocr",
        "cogvideo",
        "cogview",
        "vidu",
        "autoglm-phone",
    ];
    for prefix in NON_CHAT_PREFIXES {
        if id.starts_with(prefix) {
            return false;
        }
    }
    // TTS / audio-only / realtime / transcription variants
    if id.contains("-tts") || id.contains("-audio-") || id.ends_with("-audio") {
        return false;
    }
    if id.contains("-realtime-") || id.ends_with("-realtime") {
        return false;
    }
    if id.contains("-transcribe") {
        return false;
    }
    // Gemini live (real-time dialogue) and image-generation variants
    if id.contains("-live-") || id.contains("-image-") {
        return false;
    }
    true
}

/// Check if a model supports tool/function calling.
///
/// Most modern chat models support tools, but legacy completions-only models
/// (e.g. `babbage-002`, `davinci-002`) and non-chat models do not.
/// This is checked per-model rather than per-provider so that providers
/// exposing mixed catalogs report accurate tool support.
pub fn supports_tools_for_model(model_id: &str) -> bool {
    let id = capability_model_id(model_id);
    if !is_chat_capable_model(model_id) {
        return false;
    }
    // Legacy completions-only models — no tool support
    if id.starts_with("babbage") || id.starts_with("davinci") {
        return false;
    }
    // Non-chat model families — never support tools
    if id.starts_with("dall-e")
        || id.starts_with("gpt-image")
        || id.starts_with("tts-")
        || id.starts_with("whisper")
        || id.starts_with("text-embedding")
        || id.starts_with("claude-embedding")
        || id.starts_with("claude-embeddings")
        || id.starts_with("omni-moderation")
    {
        return false;
    }
    // Default: assume tool support for modern chat models
    true
}

/// Check if a model supports vision (image inputs).
///
/// Vision-capable models can process images in tool results and user messages.
/// When true, the runner sends images as multimodal content blocks rather than
/// stripping them from the context.
///
/// Uses a deny-list approach: most modern LLMs support vision, so unknown
/// models default to `true`. The consequence of a false positive (sending
/// images to a text-only model) is an API error — visible and diagnosable.
/// The consequence of a false negative (stripping images from a capable model)
/// is a silent failure that confuses users.
pub fn supports_vision_for_model(model_id: &str) -> bool {
    let id = capability_model_id(model_id);

    // ── Known text-only models ──────────────────────────────────────
    if id.starts_with("glm-5.3-flash") {
        return true;
    }
    if id.starts_with("deepseek-v4-pro") {
        return false;
    }
    if id.starts_with("MiniMax-M2.7") {
        return false;
    }

    // Code-focused models
    if id.starts_with("codestral") {
        return false;
    }
    // Legacy OpenAI models without vision
    if id.starts_with("gpt-3.5") || id.starts_with("text-") || id.starts_with("gpt-4-") {
        // gpt-4-turbo and gpt-4-vision variants support vision
        if id.starts_with("gpt-4-turbo") || id.starts_with("gpt-4-vision") {
            return true;
        }
        return false;
    }
    // Z.AI GLM text-only models (vision variants contain 'v' suffix)
    if id.starts_with("glm-") && !id.contains('v') {
        return false;
    }

    // ── Default: assume vision support ──────────────────────────────
    true
}

/// Parse the `(major, minor)` version from an OpenAI `gpt-<major>[.<minor>]`
/// model ID after normalizing provider prefixes and reasoning suffixes.
fn parse_gpt_major_minor(model_id: &str) -> Option<(u32, u32)> {
    let id = capability_model_id(model_id);
    let rest = id.strip_prefix("gpt-")?;
    let major_end = rest.bytes().take_while(u8::is_ascii_digit).count();
    if major_end == 0 {
        return None;
    }
    let major: u32 = rest[..major_end].parse().ok()?;
    let after_major = &rest[major_end..];
    let minor = if let Some(after_dot) = after_major.strip_prefix('.') {
        let minor_end = after_dot.bytes().take_while(u8::is_ascii_digit).count();
        if minor_end == 0 {
            0
        } else {
            after_dot[..minor_end].parse().ok()?
        }
    } else {
        0
    };
    Some((major, minor))
}

/// Returns `true` for OpenAI GPT-6 and newer models (e.g. `gpt-6-luna`,
/// `gpt-6.2-sol`, `gpt-6.2-astra`).
#[must_use]
pub fn is_gpt6_or_newer(model_id: &str) -> bool {
    parse_gpt_major_minor(model_id).is_some_and(|(major, _)| major >= 6)
}

/// Returns `true` for OpenAI GPT-6.2+ models where top-level `instructions` in
/// Responses API requests are placed after `input` and billed uncached.
///
/// For these models, static system prompts must be sent as a leading
/// `developer` message in `input` to qualify for prompt caching.
#[must_use]
pub fn prefers_developer_message_for_instructions(model_id: &str) -> bool {
    parse_gpt_major_minor(model_id)
        .is_some_and(|(major, minor)| major > 6 || (major == 6 && minor >= 2))
}

/// Check if a model supports reasoning/extended thinking.
///
/// Reasoning-capable models can use the `reasoning_effort` configuration
/// to control the depth of extended thinking. This is used by the UI and
/// validation to inform users when reasoning_effort is set on a model
/// that doesn't support it.
pub fn supports_reasoning_for_model(model_id: &str) -> bool {
    let id = capability_model_id(model_id);
    if id == "MiniMax-M3.1-Flash" {
        return true;
    }
    if id.starts_with("glm-5.3") || id == "glm-5.2" {
        return true;
    }
    // Anthropic Claude Opus 4.5+ and Sonnet 4.5+
    if id.starts_with("claude-opus-4-5")
        || id.starts_with("claude-sonnet-4-5")
        || id.starts_with("claude-opus-4-6")
        || id.starts_with("claude-sonnet-4-6")
    {
        return true;
    }
    // Claude 3.7 Sonnet supports extended thinking
    if id.starts_with("claude-3-7-sonnet") {
        return true;
    }
    // OpenAI o-series reasoning models
    if id.starts_with("o1") || id.starts_with("o3") || id.starts_with("o4") {
        return true;
    }
    // Gemini 2.5+ with thinking (2.5 Flash/Pro, 3 Flash, 3.1 Pro)
    if id.starts_with("gemini-2.5") || id.starts_with("gemini-3") {
        return true;
    }
    // OpenAI GPT-5+ (GPT-5.x, GPT-6.x, ...) models support reasoning_effort
    if parse_gpt_major_minor(model_id).is_some_and(|(major, _)| major >= 5) {
        return true;
    }
    // DeepSeek reasoning models and V4 thinking mode.
    // `deepseek-flash` is the current API id for DeepSeek-V4.1-Flash; the
    // legacy alias `deepseek-v4-flash` still resolves to the same model.
    let id_lower = id.to_ascii_lowercase();
    if id_lower.contains("deepseek-r1")
        || id_lower.contains("deepseek-reasoner")
        || id_lower.starts_with("deepseek-v4")
        || id_lower.starts_with("deepseek-flash")
    {
        return true;
    }
    // xAI Grok 3+ reasoning models (Grok 3, Grok 3 Mini, Grok 4 series)
    if id.starts_with("grok-3") || id.starts_with("grok-4") {
        return true;
    }
    // Kimi K3 uses the top-level reasoning_effort field; K2.7 Code also has thinking mode.
    if id == "kimi-k3" || id.starts_with("kimi-k2.7-code") {
        return true;
    }
    false
}

/// Capabilities that a model is known to support.
///
/// Populated at registration time from the pattern-matching heuristics.
/// Carried on `ModelInfo` so downstream code can check capabilities
/// without a provider instance or re-running the heuristic.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
pub struct ModelCapabilities {
    /// Maximum supported context window in tokens.
    pub context_window: u32,
    /// Supports chat/text-generation requests.
    pub text_generation: bool,
    /// Supports OpenAI-style function/tool calling.
    pub tools: bool,
    /// Supports image/vision inputs.
    pub vision: bool,
    /// Supports extended thinking / reasoning effort.
    pub reasoning: bool,
    /// Must be called through the OpenAI Responses API instead of Chat Completions.
    pub requires_responses_api: bool,
}

impl Default for ModelCapabilities {
    fn default() -> Self {
        Self {
            context_window: 200_000,
            text_generation: false,
            tools: false,
            vision: false,
            reasoning: false,
            requires_responses_api: false,
        }
    }
}

impl ModelCapabilities {
    /// Infer capabilities from the model ID using the pattern-matching heuristics.
    #[must_use]
    pub fn infer(model_id: &str) -> Self {
        Self {
            context_window: context_window_for_model(model_id),
            text_generation: is_chat_capable_model(model_id),
            tools: supports_tools_for_model(model_id),
            vision: supports_vision_for_model(model_id),
            reasoning: supports_reasoning_for_model(model_id),
            requires_responses_api: false,
        }
    }
}

/// Info about an available model.
#[derive(Debug, Clone, serde::Serialize)]
pub struct ModelInfo {
    pub id: String,
    pub provider: String,
    pub display_name: String,
    /// Unix timestamp from the provider API (e.g. OpenAI `created` field).
    /// `None` for static catalog entries.
    pub created_at: Option<i64>,
    /// Flagged by the provider as a recommended/flagship model.
    pub recommended: bool,
    /// Model capabilities, resolved at registration time.
    pub capabilities: ModelCapabilities,
}

#[cfg(test)]
mod tests;
