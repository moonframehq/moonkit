/// Primary authentication method used for the settings form.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AuthType {
    ApiKey,
    Oauth,
    Local,
}

impl AuthType {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::ApiKey => "api-key",
            Self::Oauth => "oauth",
            Self::Local => "local",
        }
    }
}

impl std::fmt::Display for AuthType {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str((*self).as_str())
    }
}

/// Known provider definitions used to populate the "available providers" list.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct KnownProvider {
    pub name: &'static str,
    pub display_name: &'static str,
    pub auth_type: AuthType,
    pub env_key: Option<&'static str>,
    /// Default base URL for this provider (for OpenAI-compatible providers).
    pub default_base_url: Option<&'static str>,
    /// Whether this provider requires a model to be specified.
    pub requires_model: bool,
    /// Whether the API key is optional (e.g. Ollama and LM Studio run locally
    /// without auth).
    pub key_optional: bool,
    /// Whether this provider only runs locally (binds to localhost) and should
    /// be hidden from cloud deployments. Separate from `key_optional` because a
    /// remote provider could legitimately support unauthenticated access without
    /// binding to localhost.
    pub local_only: bool,
}

impl KnownProvider {
    /// Kimi accepts both a key and a device login.
    #[must_use]
    pub fn supports_oauth(&self) -> bool {
        self.auth_type == AuthType::Oauth || self.name == "kimi-code"
    }

    /// Versioned API root for the HTTP client.
    #[must_use]
    pub fn api_root(&self) -> Option<&'static str> {
        match self.name {
            "anthropic" => Some("https://api.anthropic.com/v1"),
            "ollama" => Some("http://localhost:11434/v1"),
            "openai-codex" => Some("https://chatgpt.com/backend-api/codex"),
            "github-copilot" => Some("https://api.individual.githubcopilot.com"),
            _ => self.default_base_url,
        }
    }

    /// Returns true if this provider is local-only — runs on the user's
    /// machine and isn't reachable from cloud deployments. Used by cloud-mode
    /// filters to hide providers that bind to localhost.
    #[must_use]
    pub fn is_local_only(&self) -> bool {
        self.auth_type == AuthType::Local || self.local_only
    }
}

/// All descriptors in settings order, independent of compiled backends.
#[must_use]
pub fn known_providers() -> Vec<KnownProvider> {
    PROVIDERS.to_vec()
}

const PROVIDERS: &[KnownProvider] = &[
    // Membership/OAuth providers first — no API key needed, just sign in.
    KnownProvider {
        name: "openai-codex",
        display_name: "OpenAI Codex",
        auth_type: AuthType::Oauth,
        env_key: None,
        default_base_url: None,
        requires_model: false,
        key_optional: false,
        local_only: false,
    },
    KnownProvider {
        name: "github-copilot",
        display_name: "GitHub Copilot",
        auth_type: AuthType::Oauth,
        env_key: None,
        default_base_url: None,
        requires_model: false,
        key_optional: false,
        local_only: false,
    },
    KnownProvider {
        name: "anthropic",
        display_name: "Anthropic",
        auth_type: AuthType::ApiKey,
        env_key: Some("ANTHROPIC_API_KEY"),
        default_base_url: Some("https://api.anthropic.com"),
        requires_model: false,
        key_optional: false,
        local_only: false,
    },
    KnownProvider {
        name: "openai",
        display_name: "OpenAI",
        auth_type: AuthType::ApiKey,
        env_key: Some("OPENAI_API_KEY"),
        default_base_url: Some("https://api.openai.com/v1"),
        requires_model: false,
        key_optional: false,
        local_only: false,
    },
    KnownProvider {
        name: "gemini",
        display_name: "Google Gemini",
        auth_type: AuthType::ApiKey,
        env_key: Some("GEMINI_API_KEY"),
        default_base_url: Some("https://generativelanguage.googleapis.com/v1beta/openai"),
        requires_model: false,
        key_optional: false,
        local_only: false,
    },
    KnownProvider {
        name: "groq",
        display_name: "Groq",
        auth_type: AuthType::ApiKey,
        env_key: Some("GROQ_API_KEY"),
        default_base_url: Some("https://api.groq.com/openai/v1"),
        requires_model: false,
        key_optional: false,
        local_only: false,
    },
    KnownProvider {
        name: "xai",
        display_name: "xAI (Grok)",
        auth_type: AuthType::ApiKey,
        env_key: Some("XAI_API_KEY"),
        default_base_url: Some("https://api.x.ai/v1"),
        requires_model: false,
        key_optional: false,
        local_only: false,
    },
    KnownProvider {
        name: "deepseek",
        display_name: "DeepSeek",
        auth_type: AuthType::ApiKey,
        env_key: Some("DEEPSEEK_API_KEY"),
        default_base_url: Some("https://api.deepseek.com"),
        requires_model: false,
        key_optional: false,
        local_only: false,
    },
    KnownProvider {
        name: "fireworks",
        display_name: "Fireworks",
        auth_type: AuthType::ApiKey,
        env_key: Some("FIREWORKS_API_KEY"),
        default_base_url: Some("https://api.fireworks.ai/inference/v1"),
        requires_model: false,
        key_optional: false,
        local_only: false,
    },
    KnownProvider {
        name: "mistral",
        display_name: "Mistral",
        auth_type: AuthType::ApiKey,
        env_key: Some("MISTRAL_API_KEY"),
        default_base_url: Some("https://api.mistral.ai/v1"),
        requires_model: false,
        key_optional: false,
        local_only: false,
    },
    KnownProvider {
        name: "openrouter",
        display_name: "OpenRouter",
        auth_type: AuthType::ApiKey,
        env_key: Some("OPENROUTER_API_KEY"),
        default_base_url: Some("https://openrouter.ai/api/v1"),
        requires_model: false,
        key_optional: false,
        local_only: false,
    },
    KnownProvider {
        name: "cerebras",
        display_name: "Cerebras",
        auth_type: AuthType::ApiKey,
        env_key: Some("CEREBRAS_API_KEY"),
        default_base_url: Some("https://api.cerebras.ai/v1"),
        requires_model: false,
        key_optional: false,
        local_only: false,
    },
    KnownProvider {
        name: "minimax",
        display_name: "MiniMax",
        auth_type: AuthType::ApiKey,
        env_key: Some("MINIMAX_API_KEY"),
        default_base_url: Some("https://api.minimax.io/v1"),
        requires_model: false,
        key_optional: false,
        local_only: false,
    },
    KnownProvider {
        name: "moonshot",
        display_name: "Moonshot",
        auth_type: AuthType::ApiKey,
        env_key: Some("MOONSHOT_API_KEY"),
        default_base_url: Some("https://api.moonshot.ai/v1"),
        requires_model: false,
        key_optional: false,
        local_only: false,
    },
    KnownProvider {
        name: "zai",
        display_name: "Z.AI",
        auth_type: AuthType::ApiKey,
        env_key: Some("Z_API_KEY"),
        default_base_url: Some("https://api.z.ai/api/paas/v4"),
        requires_model: false,
        key_optional: false,
        local_only: false,
    },
    KnownProvider {
        name: "zai-code",
        display_name: "Z.AI (Coding Plan)",
        auth_type: AuthType::ApiKey,
        env_key: Some("Z_CODE_API_KEY"),
        default_base_url: Some("https://api.z.ai/api/coding/paas/v4"),
        requires_model: false,
        key_optional: false,
        local_only: false,
    },
    KnownProvider {
        name: "venice",
        display_name: "Venice",
        auth_type: AuthType::ApiKey,
        env_key: Some("VENICE_API_KEY"),
        default_base_url: Some("https://api.venice.ai/api/v1"),
        requires_model: true,
        key_optional: false,
        local_only: false,
    },
    KnownProvider {
        name: "nearai",
        display_name: "NEAR AI Cloud",
        auth_type: AuthType::ApiKey,
        env_key: Some("NEARAI_API_KEY"),
        default_base_url: Some("https://cloud-api.near.ai/v1"),
        requires_model: false,
        key_optional: false,
        local_only: false,
    },
    KnownProvider {
        name: "ollama",
        display_name: "Ollama",
        auth_type: AuthType::ApiKey,
        env_key: Some("OLLAMA_API_KEY"),
        default_base_url: Some("http://localhost:11434"),
        requires_model: false,
        key_optional: true,
        local_only: true,
    },
    KnownProvider {
        name: "lmstudio",
        display_name: "LM Studio",
        auth_type: AuthType::ApiKey,
        env_key: Some("LMSTUDIO_API_KEY"),
        default_base_url: Some("http://127.0.0.1:1234/v1"),
        requires_model: false,
        key_optional: true,
        local_only: true,
    },
    KnownProvider {
        name: "kimi-code",
        display_name: "Kimi Code",
        auth_type: AuthType::ApiKey,
        env_key: Some("KIMI_API_KEY"),
        default_base_url: Some("https://api.kimi.com/coding/v1"),
        requires_model: false,
        key_optional: false,
        local_only: false,
    },
    KnownProvider {
        name: "opencode-zen",
        display_name: "OpenCode Zen",
        auth_type: AuthType::ApiKey,
        env_key: Some("OPENCODE_ZEN_API_KEY"),
        default_base_url: Some("https://opencode.ai/zen/v1"),
        requires_model: false,
        key_optional: false,
        local_only: false,
    },
    KnownProvider {
        name: "deepinfra",
        display_name: "DeepInfra",
        auth_type: AuthType::ApiKey,
        env_key: Some("DEEPINFRA_API_KEY"),
        default_base_url: Some("https://api.deepinfra.com/v1/openai"),
        requires_model: false,
        key_optional: false,
        local_only: false,
    },
    KnownProvider {
        name: "alibaba-coding",
        display_name: "Alibaba Cloud Coding Plan",
        auth_type: AuthType::ApiKey,
        env_key: Some("ALIBABA_CODING_API_KEY"),
        default_base_url: Some("https://coding-intl.dashscope.aliyuncs.com/v1"),
        requires_model: false,
        key_optional: false,
        local_only: false,
    },
    KnownProvider {
        name: "local-llm",
        display_name: "Local LLM (Offline)",
        auth_type: AuthType::Local,
        env_key: None,
        default_base_url: None,
        requires_model: true,
        key_optional: false,
        local_only: true,
    },
];

/// Look up a configuration key, accepting the historical local alias.
#[must_use]
pub fn known_provider(name: &str) -> Option<KnownProvider> {
    let canonical = normalize_provider_name(name)?;
    PROVIDERS.iter().find(|p| p.name == canonical).copied()
}

/// Moltis config and generic environment aliases.
pub fn normalize_provider_name(value: &str) -> Option<String> {
    let normalized = value.trim().to_ascii_lowercase().replace('_', "-");
    if normalized.is_empty() {
        return None;
    }

    let canonical = match normalized.as_str() {
        "claude" => "anthropic",
        "google" | "google-gemini" => "gemini",
        "grok" => "xai",
        "local" => "local-llm",
        "z-ai" | "z.ai" | "zhipu" | "zhipu-ai" => "zai",
        "zai-code" | "zai-coding" | "zhipu-code" => "zai-code",
        "alibaba" | "alibaba-coding" | "dashscope-coding" => "alibaba-coding",
        "near-ai" | "near-ai-cloud" => "nearai",
        other => other,
    };

    Some(canonical.to_string())
}
