#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum ReasoningEffortPolicy {
    OpenAi,
    DeepSeek,
    Zai,
    KimiMax,
    Unsupported,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum CacheControlPolicy {
    None,
    OpenRouterAnthropic,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct Policies {
    pub(super) supports_model_discovery: bool,
    pub(super) supports_user_name: bool,
    pub(super) default_strict_tools: bool,
    pub(super) omits_strict_tool_field: bool,
    pub(super) rejects_null_in_enums: bool,
    pub(super) requires_gemini_tool_call_extra_content: bool,
    pub(super) default_reasoning_content_on_tool_messages: bool,
    pub(super) reasoning_content_model_prefixes: &'static [&'static str],
    /// Replay provided reasoning without inventing it for non-thinking turns.
    pub(super) optional_reasoning_content_model_prefixes: &'static [&'static str],
    /// Model-id prefixes that should disable strict tool schemas.
    ///
    /// Checked by `needs_strict_tools()` before falling back to
    /// `default_strict_tools`. Used for Fireworks Kimi router models
    /// that proxy to Moonshot (which rejects strict schemas).
    pub(super) non_strict_tools_model_prefixes: &'static [&'static str],
    pub(super) system_message_rewrite: SystemMessageRewriteStrategy,
    pub(super) qwen_models_require_single_leading_system: bool,
    pub(super) reasoning_effort_policy: ReasoningEffortPolicy,
    pub(super) cache_control_policy: CacheControlPolicy,
    pub(super) responses_required_for_reasoning_tools: bool,
}

impl Policies {
    pub(super) const DEFAULT: Self = Self {
        supports_model_discovery: true,
        supports_user_name: true,
        default_strict_tools: true,
        omits_strict_tool_field: false,
        rejects_null_in_enums: false,
        requires_gemini_tool_call_extra_content: false,
        default_reasoning_content_on_tool_messages: false,
        reasoning_content_model_prefixes: &[],
        optional_reasoning_content_model_prefixes: &[],
        non_strict_tools_model_prefixes: &[],
        system_message_rewrite: SystemMessageRewriteStrategy::None,
        qwen_models_require_single_leading_system: false,
        reasoning_effort_policy: ReasoningEffortPolicy::OpenAi,
        cache_control_policy: CacheControlPolicy::None,
        responses_required_for_reasoning_tools: false,
    };
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum SystemMessageRewriteStrategy {
    None,
    MergeLeadingSystem,
    InlineIntoFirstUser,
}

/// Fireworks Kimi model-ID prefixes.
///
/// These models proxy through Fireworks to Moonshot's Kimi API, which has
/// different schema and message requirements (no strict tools, needs
/// `reasoning_content`). Issue #810.
const FIREWORKS_KIMI_ROUTER_PREFIXES: &[&str] = &[
    "accounts/fireworks/routers/kimi",
    "accounts/fireworks/models/kimi",
];

impl Policies {
    pub(super) fn preset(config_name: &str) -> Self {
        match config_name {
            "openai" => Self {
                responses_required_for_reasoning_tools: true,
                ..Self::DEFAULT
            },
            "kimi-code" => Self {
                reasoning_effort_policy: ReasoningEffortPolicy::KimiMax,
                ..Self::DEFAULT
            },
            "mistral" => Policies {
                supports_user_name: false,
                ..Policies::DEFAULT
            },
            "openrouter" => Policies {
                default_strict_tools: false,
                cache_control_policy: CacheControlPolicy::OpenRouterAnthropic,
                ..Policies::DEFAULT
            },
            "minimax" => Policies {
                supports_model_discovery: false,
                supports_user_name: false,
                system_message_rewrite: SystemMessageRewriteStrategy::InlineIntoFirstUser,
                // Flash can omit thinking on simple tool calls. Replay reasoning
                // when present, without synthesizing it from visible text.
                optional_reasoning_content_model_prefixes: &["minimax-m3.1-flash"],
                ..Policies::DEFAULT
            },
            "moonshot" => Policies {
                default_reasoning_content_on_tool_messages: true,
                reasoning_effort_policy: ReasoningEffortPolicy::KimiMax,
                ..Policies::DEFAULT
            },
            "zai" => Policies {
                reasoning_effort_policy: ReasoningEffortPolicy::Zai,
                optional_reasoning_content_model_prefixes: &["glm-5.3", "glm-5.2"],
                ..Policies::DEFAULT
            },
            "zai-code" => Policies {
                reasoning_effort_policy: ReasoningEffortPolicy::Zai,
                optional_reasoning_content_model_prefixes: &["glm-5.3", "glm-5.2"],
                ..Policies::DEFAULT
            },
            "nearai" => Policies {
                // NEAR AI does not support the `strict` field in tool schemas.
                default_strict_tools: false,
                omits_strict_tool_field: true,
                reasoning_effort_policy: ReasoningEffortPolicy::Unsupported,
                ..Policies::DEFAULT
            },
            "deepseek" => Policies {
                reasoning_effort_policy: ReasoningEffortPolicy::DeepSeek,
                reasoning_content_model_prefixes: &["deepseek-v4", "deepseek-flash"],
                // Thinking with tools requires replay on all assistant turns,
                // including preceding answers that did not call a tool.
                optional_reasoning_content_model_prefixes: &["deepseek-v4", "deepseek-flash"],
                ..Policies::DEFAULT
            },
            "fireworks" => Policies {
                rejects_null_in_enums: true,
                // Kimi router models proxy to Moonshot which requires
                // reasoning_content and rejects strict tool schemas (#810).
                reasoning_content_model_prefixes: FIREWORKS_KIMI_ROUTER_PREFIXES,
                non_strict_tools_model_prefixes: FIREWORKS_KIMI_ROUTER_PREFIXES,
                ..Policies::DEFAULT
            },
            "ollama" => Policies {
                qwen_models_require_single_leading_system: true,
                ..Policies::DEFAULT
            },
            "alibaba-coding" => Policies {
                qwen_models_require_single_leading_system: true,
                ..Policies::DEFAULT
            },
            "gemini" => Policies {
                default_strict_tools: false,
                requires_gemini_tool_call_extra_content: true,
                ..Policies::DEFAULT
            },
            _ => Self::DEFAULT,
        }
    }
}
