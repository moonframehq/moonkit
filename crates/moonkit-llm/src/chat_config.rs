use serde::{Deserialize, Serialize};

use super::ReasoningEffort;

/// Chat configuration.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ChatConfig {
    /// Default reasoning effort for model-less and new main sessions.
    /// Omission preserves Off; an explicit session Off or level takes precedence.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reasoning_default: Option<ReasoningEffort>,
    /// Automatically generate a session title after the first exchange.
    #[serde(default = "default_auto_title")]
    pub auto_title: bool,
    /// How to handle messages that arrive while an agent run is active.
    #[serde(default = "default_message_queue_mode")]
    pub message_queue_mode: MessageQueueMode,
    /// How `MEMORY.md` is loaded into the prompt for an ongoing session.
    #[serde(default = "default_prompt_memory_mode")]
    pub prompt_memory_mode: PromptMemoryMode,
    /// Maximum characters from each workspace prompt file (`AGENTS.md`, `TOOLS.md`).
    #[serde(default = "default_workspace_file_max_chars")]
    pub workspace_file_max_chars: usize,
    /// Command run before each turn to generate additional prompt context.
    ///
    /// Stdout is appended to project context for normal Moltis chat runs and
    /// external-agent context snapshots. Failures are logged and ignored.
    #[serde(default)]
    pub context_command: Option<String>,
    /// Preferred model IDs to show first in selectors (full or raw model IDs).
    pub priority_models: Vec<String>,
    /// Legacy model allowlist. Kept for backward compatibility.
    /// Model visibility is provider-driven (`providers.<name>.models` +
    /// live discovery), so this field is currently ignored.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub allowed_models: Vec<String>,
    /// Compaction strategy and tuning knobs. See [`CompactionConfig`].
    #[serde(default)]
    pub compaction: CompactionConfig,
}

fn default_auto_title() -> bool {
    true
}

fn default_message_queue_mode() -> MessageQueueMode {
    MessageQueueMode::Followup
}

fn default_prompt_memory_mode() -> PromptMemoryMode {
    PromptMemoryMode::LiveReload
}

fn default_workspace_file_max_chars() -> usize {
    32_000
}

impl Default for ChatConfig {
    fn default() -> Self {
        Self {
            reasoning_default: None,
            auto_title: default_auto_title(),
            message_queue_mode: default_message_queue_mode(),
            prompt_memory_mode: default_prompt_memory_mode(),
            workspace_file_max_chars: default_workspace_file_max_chars(),
            context_command: None,
            priority_models: Vec::new(),
            allowed_models: Vec::new(),
            compaction: CompactionConfig::default(),
        }
    }
}

// ── Compaction ────────────────────────────────────────────────────────────

/// Strategy requested when history approaches the model context limit.
/// The host or runner implements compaction.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CompactionMode {
    /// Summarize message structure without a model call.
    #[default]
    Deterministic,
    /// Keep the head and a budgeted tail verbatim, pruning the middle.
    RecencyPreserving,
    /// Use a model to summarize the middle while preserving the head and tail.
    Structured,
    /// Replace history with one model-generated summary.
    LlmReplace,
}

/// Tunable knobs for compaction. Lives under `chat.compaction`.
///
/// Field interpretation depends on the selected [`CompactionMode`]:
/// [`CompactionMode::Deterministic`] only looks at `mode`; the LLM and
/// recency-preserving modes use the full set.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct CompactionConfig {
    /// Which compaction strategy to use. Default: `deterministic`.
    #[serde(default)]
    pub mode: CompactionMode,

    /// Fraction of the context window at which automatic compaction fires.
    /// Moltis uses the default for values outside 0.1 through 0.95.
    #[serde(default = "default_compaction_threshold")]
    pub threshold_percent: f32,

    /// Number of head messages preserved verbatim by recency-preserving and
    /// structured modes (system prompt + first exchange). Default: `3`.
    #[serde(default = "default_compaction_protect_head")]
    pub protect_head: u32,

    /// Minimum number of tail messages preserved verbatim as a floor under
    /// the token-budget cut. Default: `20`.
    #[serde(default = "default_compaction_protect_tail_min")]
    pub protect_tail_min: u32,

    /// Size of the tail protection window as a fraction of
    /// `threshold_percent × context_window`. For example, on a 200K model
    /// with the defaults (`threshold_percent = 0.95`,
    /// `tail_budget_ratio = 0.20`) the tail keeps up to 38 000 tokens
    /// verbatim. Default: `0.20`.
    #[serde(default = "default_compaction_tail_ratio")]
    pub tail_budget_ratio: f32,

    /// Tool-result content longer than this many characters is replaced
    /// with a short placeholder when `recency_preserving` / `structured`
    /// modes prune the middle region. Default: `200`.
    #[serde(default = "default_compaction_tool_prune_chars")]
    pub tool_prune_char_threshold: u32,

    /// Optional provider-qualified model for summaries.
    #[serde(default)]
    pub summary_model: Option<String>,

    /// Maximum output tokens for a summary. Zero requests the provider default.
    #[serde(default = "default_compaction_max_summary_tokens")]
    pub max_summary_tokens: u32,

    /// Include a settings hint in compaction notifications.
    #[serde(default = "default_compaction_show_settings_hint")]
    pub show_settings_hint: bool,
}

fn default_compaction_threshold() -> f32 {
    0.95
}

fn default_compaction_protect_head() -> u32 {
    3
}

fn default_compaction_protect_tail_min() -> u32 {
    20
}

fn default_compaction_tail_ratio() -> f32 {
    0.20
}

fn default_compaction_tool_prune_chars() -> u32 {
    200
}

fn default_compaction_max_summary_tokens() -> u32 {
    4_096
}

fn default_compaction_show_settings_hint() -> bool {
    true
}

impl Default for CompactionConfig {
    fn default() -> Self {
        Self {
            mode: CompactionMode::default(),
            threshold_percent: default_compaction_threshold(),
            protect_head: default_compaction_protect_head(),
            protect_tail_min: default_compaction_protect_tail_min(),
            tail_budget_ratio: default_compaction_tail_ratio(),
            tool_prune_char_threshold: default_compaction_tool_prune_chars(),
            summary_model: None,
            max_summary_tokens: default_compaction_max_summary_tokens(),
            show_settings_hint: default_compaction_show_settings_hint(),
        }
    }
}

/// Behaviour when `chat.send()` is called during an active run.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum MessageQueueMode {
    /// Queue each message; replay them one-by-one after the current run.
    #[default]
    Followup,
    /// Buffer messages; concatenate and process as a single message after the current run.
    Collect,
}

/// How prompt memory is loaded across turns in the same session.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum PromptMemoryMode {
    /// Reload `MEMORY.md` from disk before each turn.
    #[default]
    LiveReload,
    /// Freeze the initial `MEMORY.md` content for the lifetime of the session.
    FrozenAtSessionStart,
}

/// How tool schemas are presented to the model.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ToolRegistryMode {
    /// All tool schemas are sent to the model on every turn (default).
    #[default]
    Full,
    /// Only `tool_search` is sent; the model discovers and activates tools on demand.
    Lazy,
}

/// Auxiliary model assignments for side tasks.
///
/// Route compression, title generation, and vision to cheaper/faster models
/// while keeping the main session on a more capable model. Falls back to the
/// session's primary provider when a field is `None`.
///
/// ```toml
/// [auxiliary]
/// compaction = "openrouter/google/gemini-2.5-flash"
/// title_generation = "openrouter/google/gemini-2.5-flash"
/// ```
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct AuxiliaryModelsConfig {
    /// Model for context compaction/summarization.
    /// Overrides `chat.compaction.summary_model` when set.
    pub compaction: Option<String>,
    /// Model for session title generation.
    pub title_generation: Option<String>,
    /// Model for vision/image analysis tasks.
    pub vision: Option<String>,
}
