//! Local, one-request provider control pipe. Never put these requests or
//! login events on the chat wire, in logs, or in shared preferences.

mod local;
pub use local::{LocalAction, LocalModel, LocalSearchResult, LocalState, LocalSuggestion};

pub use moonkit_llm::{
    CacheRetention, ProviderStreamTransport, ReasoningEffort, ToolMode, WireApi,
};
use serde::{Deserialize, Serialize};

/// Destination for a single type of auxiliary request.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum AuxiliaryRole {
    Compaction,
    Titles,
    Vision,
}

/// Availability recorded for one model in this profile.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum ModelStatus {
    #[default]
    Untested,
    Supported,
    Unsupported,
    Limited,
    Unavailable,
}

impl ModelStatus {
    /// Whether the model can receive requests through an indirect route.
    #[must_use]
    pub fn routable(self) -> bool {
        matches!(self, Self::Untested | Self::Supported)
    }
}

/// Optional ACP hint. The parent can prepare a durable receipt, but only
/// the final response confirms that the worker committed the turn.
pub const PREPARE_END: &str = "sheprd/prepareTurnEnd";

pub const VERSION: u8 = 1;
pub const MAX_FALLBACKS: usize = 8;
pub const REQUEST_LIMIT: usize = 256 * 1024;
pub const EVENT_LIMIT: usize = 4 * 1024 * 1024;

#[derive(Clone, Serialize, Deserialize)]
pub struct Request {
    pub version: u8,
    pub profile: String,
    #[serde(flatten)]
    pub op: Operation,
}

impl Request {
    pub fn new(profile: &str, op: Operation) -> Self {
        Self {
            version: VERSION,
            profile: profile.into(),
            op,
        }
    }
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case", deny_unknown_fields)]
pub enum Operation {
    Snapshot,
    /// Copy one reviewed local source into a new, endpoint-bound account.
    Import {
        revision: u64,
        source: String,
        kind: String,
        audience: String,
        alias: String,
        consent: bool,
    },
    Auxiliary {
        revision: u64,
        role: AuxiliaryRole,
        choice: Option<String>,
        consent: bool,
    },
    Local {
        revision: u64,
        action: LocalAction,
    },
    Test {
        revision: u64,
        draft: Draft,
    },
    Save {
        revision: u64,
        draft: Draft,
    },
    Oauth {
        revision: u64,
        draft: Draft,
    },
    /// Codex paste-back login. Send one Control::Callback on the same
    /// stdin pipe after Event::Login. Leave the pipe open until completion.
    OauthManual {
        revision: u64,
        draft: Draft,
    },
    Refresh {
        revision: u64,
        id: String,
    },
    Enable {
        revision: u64,
        id: String,
        enabled: bool,
    },
    SignOut {
        revision: u64,
        id: String,
    },
    Remove {
        revision: u64,
        id: String,
    },
    Detect {
        revision: u64,
        id: String,
        billable: bool,
        model: Option<String>,
    },
    Select {
        revision: u64,
        choice: String,
    },
    Tune {
        revision: u64,
        choice: String,
        tuning: Tuning,
    },
    Model {
        revision: u64,
        choice: String,
        enabled: bool,
        favorite: bool,
        reasoning: Option<ReasoningEffort>,
    },
}

impl Operation {
    pub fn helper_timeout(&self) -> std::time::Duration {
        if let Self::Local {
            action: LocalAction::Download { .. },
            ..
        } = self
        {
            std::time::Duration::from_secs(31 * 60)
        } else {
            std::time::Duration::from_secs(900)
        }
    }
}

#[derive(Clone, Default, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Draft {
    pub id: Option<String>,
    pub kind: String,
    pub alias: String,
    pub endpoint: String,
    pub models: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub key: Option<String>,
}

/// Additional input on an existing private request only. Callback state is
/// tied to the helper process that issued the corresponding Login event.
#[derive(Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case", deny_unknown_fields)]
pub enum Control {
    Cancel,
    Callback { input: String },
}

/// Versioned envelope. Only Snapshot is safe to publish to the UI.
#[derive(Serialize, Deserialize)]
pub struct Response {
    pub version: u8,
    #[serde(flatten)]
    pub event: Event,
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(tag = "event", rename_all = "snake_case")]
#[allow(
    clippy::large_enum_variant,
    reason = "One bounded event at a time on the control pipe"
)]
pub enum Event {
    Progress {
        message: String,
    },
    Login {
        url: String,
        code: String,
        expires_in: u64,
    },
    Result {
        snapshot: Snapshot,
    },
    Error {
        code: String,
        message: String,
    },
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ImportSource {
    pub source: String,
    pub kind: String,
    pub audience: String,
    pub label: String,
}

/// Each value is an opaque Model.choice from this exact profile.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Auxiliary {
    pub compaction: Option<String>,
    pub vision: Option<String>,
    pub titles: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Snapshot {
    /// Options only. No discovery of account existence before consent.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub imports: Vec<ImportSource>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub auxiliary: Option<Auxiliary>,
    /// Older helpers support neither custom streaming nor ordered fallbacks.
    #[serde(default)]
    pub supports_routing: bool,
    #[serde(default)]
    pub supports_local: bool,
    /// Present on the result of an explicit local operation. Ordinary
    /// snapshots do not contact the inference service.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub local: Option<LocalState>,
    pub profile: String,
    pub revision: u64,
    pub catalog: Vec<Preset>,
    pub providers: Vec<Provider>,
    pub default_choice: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Preset {
    pub kind: String,
    pub name: String,
    pub endpoint: String,
    pub auth: String,
    pub available: bool,
    #[serde(default)]
    pub supports_oauth: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Provider {
    pub id: String,
    pub kind: String,
    pub alias: String,
    pub endpoint: String,
    pub enabled: bool,
    pub ready: bool,
    pub has_key: bool,
    /// User-specified IDs, separate from live discovery. Send as draft.models on edit.
    #[serde(default)]
    pub manual: Vec<String>,
    pub models: Vec<Model>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Model {
    pub id: String,
    /// Opaque host selection, scoped to one provider instance and endpoint.
    pub choice: String,
    pub status: ModelStatus,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    pub enabled: bool,
    #[serde(default)]
    pub favorite: bool,
    pub reasoning: Option<ReasoningEffort>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub advertised_context: Option<u32>,
    #[serde(default, skip_serializing_if = "Tuning::is_empty")]
    pub tuning: Tuning,
}

/// Optional per-choice overrides. The host checks the combination against
/// the selected provider before publishing settings.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Tuning {
    pub context_window: Option<u32>,
    pub tool_mode: Option<ToolMode>,
    pub strict_tools: Option<bool>,
    pub cache_retention: Option<CacheRetention>,
    pub wire_api: Option<WireApi>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub stream_transport: Option<ProviderStreamTransport>,
    /// Explicit opt-in. List each destination by its opaque Model.choice
    /// in the confirmed order. Only the primary's direct list applies.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub fallbacks: Vec<String>,
}

impl Tuning {
    fn is_empty(&self) -> bool {
        self == &Self::default()
    }
}
