use super::ChatTemplateHint;
/// Definition of a local model in the registry.
#[derive(Debug, Clone)]
pub struct LocalModelDef {
    /// Model identifier (e.g., "qwen2.5-coder-7b-q4_k_m").
    pub id: &'static str,
    /// Human-readable display name.
    pub display_name: &'static str,
    /// HuggingFace repository for GGUF format.
    pub gguf_repo: &'static str,
    /// GGUF filename in the repository.
    pub gguf_filename: &'static str,
    /// HuggingFace repository for MLX format (if available).
    pub mlx_repo: Option<&'static str>,
    /// Minimum RAM required in GB.
    pub min_ram_gb: u32,
    /// Context window size in tokens.
    pub context_window: u32,
    /// Chat template hint for formatting messages.
    pub chat_template: Option<ChatTemplateHint>,
}

impl LocalModelDef {
    /// HuggingFace download URL for the GGUF file.
    #[must_use]
    pub fn gguf_url(&self) -> String {
        format!(
            "https://huggingface.co/{}/resolve/main/{}",
            self.gguf_repo, self.gguf_filename
        )
    }

    /// Check if this model has an MLX version available.
    #[must_use]
    pub fn has_mlx(&self) -> bool {
        self.mlx_repo.is_some()
    }
}
/// Model registry — all known local models.
///
/// Models support both GGUF and MLX formats where available.
pub static MODEL_REGISTRY: &[LocalModelDef] = &[
    // ── 4GB tier (Tiny) ────────────────────────────────────────────────────
    LocalModelDef {
        id: "qwen2.5-coder-1.5b-q4_k_m",
        display_name: "Qwen 2.5 Coder 1.5B (Q4_K_M)",
        gguf_repo: "Qwen/Qwen2.5-Coder-1.5B-Instruct-GGUF",
        gguf_filename: "qwen2.5-coder-1.5b-instruct-q4_k_m.gguf",
        mlx_repo: Some("mlx-community/Qwen2.5-Coder-1.5B-Instruct-4bit"),
        min_ram_gb: 4,
        context_window: 32_768,
        chat_template: Some(ChatTemplateHint::ChatML),
    },
    LocalModelDef {
        id: "llama-3.2-1b-q4_k_m",
        display_name: "Llama 3.2 1B (Q4_K_M)",
        gguf_repo: "bartowski/Llama-3.2-1B-Instruct-GGUF",
        gguf_filename: "Llama-3.2-1B-Instruct-Q4_K_M.gguf",
        mlx_repo: Some("mlx-community/Llama-3.2-1B-Instruct-4bit"),
        min_ram_gb: 4,
        context_window: 128_000,
        chat_template: Some(ChatTemplateHint::Llama3),
    },
    // ── 8GB tier (Small) ───────────────────────────────────────────────────
    LocalModelDef {
        id: "qwen2.5-coder-7b-q4_k_m",
        display_name: "Qwen 2.5 Coder 7B (Q4_K_M)",
        gguf_repo: "Qwen/Qwen2.5-Coder-7B-Instruct-GGUF",
        gguf_filename: "qwen2.5-coder-7b-instruct-q4_k_m.gguf",
        mlx_repo: Some("mlx-community/Qwen2.5-Coder-7B-Instruct-4bit"),
        min_ram_gb: 8,
        context_window: 32_768,
        chat_template: Some(ChatTemplateHint::ChatML),
    },
    LocalModelDef {
        id: "llama-3.2-3b-q4_k_m",
        display_name: "Llama 3.2 3B (Q4_K_M)",
        gguf_repo: "bartowski/Llama-3.2-3B-Instruct-GGUF",
        gguf_filename: "Llama-3.2-3B-Instruct-Q4_K_M.gguf",
        mlx_repo: Some("mlx-community/Llama-3.2-3B-Instruct-4bit"),
        min_ram_gb: 8,
        context_window: 128_000,
        chat_template: Some(ChatTemplateHint::Llama3),
    },
    LocalModelDef {
        id: "deepseek-coder-6.7b-q4_k_m",
        display_name: "DeepSeek Coder 6.7B (Q4_K_M)",
        gguf_repo: "TheBloke/deepseek-coder-6.7B-instruct-GGUF",
        gguf_filename: "deepseek-coder-6.7b-instruct.Q4_K_M.gguf",
        mlx_repo: None, // No MLX version available
        min_ram_gb: 8,
        context_window: 16_384,
        chat_template: Some(ChatTemplateHint::DeepSeek),
    },
    // ── 16GB tier (Medium) ─────────────────────────────────────────────────
    LocalModelDef {
        id: "qwen2.5-coder-14b-q4_k_m",
        display_name: "Qwen 2.5 Coder 14B (Q4_K_M)",
        gguf_repo: "Qwen/Qwen2.5-Coder-14B-Instruct-GGUF",
        gguf_filename: "qwen2.5-coder-14b-instruct-q4_k_m.gguf",
        mlx_repo: Some("mlx-community/Qwen2.5-Coder-14B-Instruct-4bit"),
        min_ram_gb: 16,
        context_window: 32_768,
        chat_template: Some(ChatTemplateHint::ChatML),
    },
    LocalModelDef {
        id: "codestral-22b-q4_k_m",
        display_name: "Codestral 22B (Q4_K_M)",
        gguf_repo: "bartowski/Codestral-22B-v0.1-GGUF",
        gguf_filename: "Codestral-22B-v0.1-Q4_K_M.gguf",
        mlx_repo: Some("mlx-community/Codestral-22B-v0.1-4bit"),
        min_ram_gb: 16,
        context_window: 32_768,
        chat_template: Some(ChatTemplateHint::Mistral),
    },
    LocalModelDef {
        id: "mistral-7b-q5_k_m",
        display_name: "Mistral 7B Instruct (Q5_K_M)",
        gguf_repo: "TheBloke/Mistral-7B-Instruct-v0.2-GGUF",
        gguf_filename: "mistral-7b-instruct-v0.2.Q5_K_M.gguf",
        mlx_repo: Some("mlx-community/Mistral-7B-Instruct-v0.2-4bit"),
        min_ram_gb: 12,
        context_window: 32_768,
        chat_template: Some(ChatTemplateHint::Mistral),
    },
    LocalModelDef {
        id: "llama-3.1-8b-q4_k_m",
        display_name: "Llama 3.1 8B (Q4_K_M)",
        gguf_repo: "bartowski/Meta-Llama-3.1-8B-Instruct-GGUF",
        gguf_filename: "Meta-Llama-3.1-8B-Instruct-Q4_K_M.gguf",
        mlx_repo: Some("mlx-community/Meta-Llama-3.1-8B-Instruct-4bit"),
        min_ram_gb: 12,
        context_window: 128_000,
        chat_template: Some(ChatTemplateHint::Llama3),
    },
    // ── 32GB tier (Large) ──────────────────────────────────────────────────
    LocalModelDef {
        id: "qwen3.6-35b-a3b-q4_k_m",
        display_name: "Qwen 3.6 35B-A3B MoE (Q4_K_M)",
        gguf_repo: "unsloth/Qwen3.6-35B-A3B-GGUF",
        gguf_filename: "Qwen3.6-35B-A3B-UD-Q4_K_M.gguf",
        mlx_repo: Some("mlx-community/Qwen3.6-35B-A3B-4bit"),
        min_ram_gb: 32,
        context_window: 262_144,
        chat_template: Some(ChatTemplateHint::ChatML),
    },
    LocalModelDef {
        id: "qwen3.6-27b-q4_k_m",
        display_name: "Qwen 3.6 27B (Q4_K_M)",
        gguf_repo: "unsloth/Qwen3.6-27B-GGUF",
        gguf_filename: "Qwen3.6-27B-Q4_K_M.gguf",
        mlx_repo: Some("mlx-community/Qwen3.6-27B-4bit"),
        min_ram_gb: 32,
        context_window: 262_144,
        chat_template: Some(ChatTemplateHint::ChatML),
    },
    LocalModelDef {
        id: "qwen2.5-coder-32b-q4_k_m",
        display_name: "Qwen 2.5 Coder 32B (Q4_K_M)",
        gguf_repo: "Qwen/Qwen2.5-Coder-32B-Instruct-GGUF",
        gguf_filename: "qwen2.5-coder-32b-instruct-q4_k_m.gguf",
        mlx_repo: Some("mlx-community/Qwen2.5-Coder-32B-Instruct-4bit"),
        min_ram_gb: 32,
        context_window: 32_768,
        chat_template: Some(ChatTemplateHint::ChatML),
    },
    LocalModelDef {
        id: "deepseek-coder-33b-q4_k_m",
        display_name: "DeepSeek Coder 33B (Q4_K_M)",
        gguf_repo: "TheBloke/deepseek-coder-33B-instruct-GGUF",
        gguf_filename: "deepseek-coder-33b-instruct.Q4_K_M.gguf",
        mlx_repo: None,
        min_ram_gb: 32,
        context_window: 16_384,
        chat_template: Some(ChatTemplateHint::DeepSeek),
    },
    LocalModelDef {
        id: "llama-3.1-70b-q2_k",
        display_name: "Llama 3.1 70B (Q2_K)",
        gguf_repo: "bartowski/Meta-Llama-3.1-70B-Instruct-GGUF",
        gguf_filename: "Meta-Llama-3.1-70B-Instruct-Q2_K.gguf",
        mlx_repo: None, // Too large for most MLX setups
        min_ram_gb: 48,
        context_window: 128_000,
        chat_template: Some(ChatTemplateHint::Llama3),
    },
];

/// Find a model definition by ID.
#[must_use]
pub fn find_model(id: &str) -> Option<&'static LocalModelDef> {
    MODEL_REGISTRY.iter().find(|m| m.id == id)
}

/// Legacy standalone MLX identifiers from Moltis's GGUF registry.
#[derive(Clone, Copy, Debug)]
pub struct MlxModelDef {
    pub id: &'static str,
    pub repo: &'static str,
    pub min_ram_gb: u32,
    pub context_window: u32,
    pub chat_template: ChatTemplateHint,
}
pub static MLX_MODELS: &[MlxModelDef] = &[
    MlxModelDef {
        id: "mlx-qwen2.5-coder-1.5b-4bit",
        repo: "mlx-community/Qwen2.5-Coder-1.5B-Instruct-4bit",
        min_ram_gb: 4,
        context_window: 32_768,
        chat_template: ChatTemplateHint::ChatML,
    },
    MlxModelDef {
        id: "mlx-llama-3.2-1b-4bit",
        repo: "mlx-community/Llama-3.2-1B-Instruct-4bit",
        min_ram_gb: 4,
        context_window: 128_000,
        chat_template: ChatTemplateHint::Llama3,
    },
    MlxModelDef {
        id: "mlx-qwen2.5-coder-7b-4bit",
        repo: "mlx-community/Qwen2.5-Coder-7B-Instruct-4bit",
        min_ram_gb: 8,
        context_window: 32_768,
        chat_template: ChatTemplateHint::ChatML,
    },
    MlxModelDef {
        id: "mlx-llama-3.2-3b-4bit",
        repo: "mlx-community/Llama-3.2-3B-Instruct-4bit",
        min_ram_gb: 8,
        context_window: 128_000,
        chat_template: ChatTemplateHint::Llama3,
    },
    MlxModelDef {
        id: "mlx-qwen2.5-coder-14b-4bit",
        repo: "mlx-community/Qwen2.5-Coder-14B-Instruct-4bit",
        min_ram_gb: 16,
        context_window: 32_768,
        chat_template: ChatTemplateHint::ChatML,
    },
    MlxModelDef {
        id: "mlx-mistral-7b-4bit",
        repo: "mlx-community/Mistral-7B-Instruct-v0.3-4bit",
        min_ram_gb: 8,
        context_window: 32_768,
        chat_template: ChatTemplateHint::Mistral,
    },
    MlxModelDef {
        id: "mlx-llama-3.1-8b-4bit",
        repo: "mlx-community/Meta-Llama-3.1-8B-Instruct-4bit",
        min_ram_gb: 8,
        context_window: 128_000,
        chat_template: ChatTemplateHint::Llama3,
    },
    MlxModelDef {
        id: "mlx-qwen2.5-coder-32b-4bit",
        repo: "mlx-community/Qwen2.5-Coder-32B-Instruct-4bit",
        min_ram_gb: 32,
        context_window: 32_768,
        chat_template: ChatTemplateHint::ChatML,
    },
    MlxModelDef {
        id: "mlx-llama-3.1-70b-4bit",
        repo: "mlx-community/Meta-Llama-3.1-70B-Instruct-4bit",
        min_ram_gb: 48,
        context_window: 128_000,
        chat_template: ChatTemplateHint::Llama3,
    },
];
