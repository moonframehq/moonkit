use {
    crate::{Error, Result},
    serde::{Deserialize, Serialize},
};

// The order here is also the order shown in pickers.
macro_rules! reasoning_levels {
    ($($variant:ident => ($wire:literal, $label:literal $(, $alias:literal)?)),+ $(,)?) => {
        /// Requested reasoning budget. Providers may map levels to their nearest equivalent.
        #[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
        pub enum ReasoningEffort {
            $(#[serde(rename = $wire $(, alias = $alias)?)] $variant),+
        }

        impl ReasoningEffort {
            /// All levels in ascending order.
            pub const ALL: &[Self] = &[$(Self::$variant),+];

            /// Stable wire name.
            #[must_use]
            pub const fn as_str(self) -> &'static str {
                match self { $(Self::$variant => $wire),+ }
            }

            /// Human-readable label for UI display.
            #[must_use]
            pub const fn label(self) -> &'static str {
                match self { $(Self::$variant => $label),+ }
            }
        }

        impl TryFrom<&str> for ReasoningEffort {
            type Error = Error;

            fn try_from(value: &str) -> Result<Self> {
                match value {
                    $($wire $(| $alias)? => Ok(Self::$variant),)+
                    other => Err(Error::UnknownReasoningEffort(other.to_owned())),
                }
            }
        }
    };
}

reasoning_levels! {
    Minimal => ("minimal", "Minimal"),
    Low => ("low", "Low"),
    Medium => ("medium", "Medium"),
    High => ("high", "High"),
    ExtraHigh => ("xhigh", "Extra High", "extra-high"),
    Max => ("max", "Max"),
}

/// Per-request tool choice requested by the agent harness.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ToolChoice {
    Auto,
    Any,
    None,
    Tool { name: String },
}

/// Per-agent-run controls for tool visibility, provider tool selection, and
/// request-scoped session affinity (e.g. prompt cache routing).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct AgentToolControls {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub active_tools: Option<Vec<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tool_choice: Option<ToolChoice>,
    /// Runtime session identifier used by providers for stable per-session
    /// prompt cache routing (never persisted to config files).
    #[serde(skip)]
    pub session_key: Option<String>,
}

impl AgentToolControls {
    #[must_use]
    pub fn from_tool_context(tool_context: Option<&serde_json::Value>) -> Self {
        let Some(context) = tool_context else {
            return Self::default();
        };

        let active_tools = context.get("active_tools").and_then(|value| {
            value.as_array().map(|items| {
                items
                    .iter()
                    .filter_map(serde_json::Value::as_str)
                    .map(str::trim)
                    .filter(|name| !name.is_empty())
                    .map(str::to_string)
                    .collect::<Vec<_>>()
            })
        });

        let tool_choice = context
            .get("tool_choice")
            .filter(|value| !value.is_null())
            .and_then(|value| serde_json::from_value(value.clone()).ok());

        let session_key = context
            .get("_session_key")
            .and_then(serde_json::Value::as_str)
            .map(str::trim)
            .filter(|key| !key.is_empty())
            .map(str::to_string);

        Self {
            active_tools,
            tool_choice,
            session_key,
        }
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.active_tools.is_none() && self.tool_choice.is_none()
    }

    /// Validate that `tool_choice` and `active_tools` are mutually consistent.
    pub fn validate(&self) -> Result<()> {
        let Some(ToolChoice::Tool { name }) = &self.tool_choice else {
            return Ok(());
        };
        if name.trim().is_empty() {
            return Err(Error::EmptyToolName);
        }
        if let Some(active) = &self.active_tools
            && !active.contains(name)
        {
            return Err(Error::InactiveTool { name: name.clone() });
        }
        Ok(())
    }
}

/// Provider-facing fields of a Moltis agent preset. Hosts can flatten this
/// into their preset alongside identity, permission and sandbox policy.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct AgentModelConfig {
    pub model: Option<String>,
    /// Explicit destinations in preference order. Hosts must authorize each one.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub fallback_models: Vec<String>,
    pub reasoning_effort: Option<ReasoningEffort>,
    #[serde(skip_serializing_if = "AgentToolControls::is_empty")]
    pub tool_controls: AgentToolControls,
}
