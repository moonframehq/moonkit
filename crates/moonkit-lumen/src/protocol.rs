//! Local, one-request provider control pipe. Never put these requests or
//! login events on the chat wire, in logs, or in shared preferences.

mod local;
pub use local::{LocalAction, LocalModel, LocalSearchResult, LocalState, LocalSuggestion};

use serde::{Deserialize, Serialize};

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
        role: String,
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
        reasoning: Option<String>,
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
    pub status: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    pub enabled: bool,
    #[serde(default)]
    pub favorite: bool,
    pub reasoning: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub advertised_context: Option<u32>,
    #[serde(default, skip_serializing_if = "Tuning::is_empty")]
    pub tuning: Tuning,
}

/// Optional per-choice overrides. The host validates the strings against
/// Moonkit's configuration types before publishing any settings.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Tuning {
    pub context_window: Option<u32>,
    pub tool_mode: Option<String>,
    pub strict_tools: Option<bool>,
    pub cache_retention: Option<String>,
    pub wire_api: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub stream_transport: Option<String>,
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn routing_is_opt_in_and_legacy_tuning_stays_compatible() -> Result<(), serde_json::Error> {
        let old: Snapshot = serde_json::from_str(
            r#"{"profile":"simple","revision":1,"catalog":[],"providers":[]}"#,
        )?;
        assert!(!old.supports_routing);
        assert!(!old.supports_local);
        assert!(old.imports.is_empty());
        assert!(old.auxiliary.is_none());
        assert!(old.local.is_none());
        let mut tuning: Tuning = serde_json::from_str(r#"{"wire_api":"responses"}"#)?;
        assert_eq!(tuning.stream_transport, None);
        assert!(tuning.fallbacks.is_empty());
        let old_wire = serde_json::to_value(&tuning)?;
        assert!(old_wire.get("stream_transport").is_none());
        assert!(old_wire.get("fallbacks").is_none());

        tuning.stream_transport = Some("auto".into());
        tuning.fallbacks = vec!["second".into(), "first".into()];
        let wire = serde_json::to_value(&tuning)?;
        assert_eq!(wire["stream_transport"], "auto");
        assert_eq!(wire["fallbacks"], serde_json::json!(["second", "first"]));
        assert_eq!(serde_json::from_value::<Tuning>(wire)?, tuning);
        Ok(())
    }

    #[test]
    fn local_controls_reject_paths_and_implicit_downloads() -> Result<(), serde_json::Error> {
        let raw = r#"{"version":1,"profile":"simple","op":"local","revision":2,"action":{"kind":"download","backend":"GGUF","id":"lab/model","filename":"model.gguf","consent":true}}"#;
        let request: Request = serde_json::from_str(raw)?;
        assert_eq!(serde_json::to_value(&request)?["action"]["id"], "lab/model");
        assert!(request.op.helper_timeout() > Operation::Snapshot.helper_timeout());
        assert!(serde_json::from_str::<Request>(&raw.replace("filename", "path")).is_err());
        assert!(serde_json::from_str::<Request>(&raw.replace(",\"consent\":true", "")).is_err());
        Ok(())
    }

    #[test]
    fn import_requires_an_explicit_source_audience_and_consent() -> Result<(), serde_json::Error> {
        let json = r#"{"version":1,"profile":"simple","op":"import","revision":1,"source":"env:OPENAI_API_KEY","kind":"openai","audience":"https://api.openai.com/v1","alias":"Work","consent":true}"#;
        let request: Request = serde_json::from_str(json)?;
        assert!(matches!(request.op, Operation::Import {
            consent: true,
            ..
        }));
        for key in ["source", "audience", "consent"] {
            let mut value: serde_json::Value = serde_json::from_str(json)?;
            if let Some(object) = value.as_object_mut() {
                object.remove(key);
            }
            assert!(serde_json::from_value::<Request>(value).is_err());
        }
        assert!(serde_json::from_str::<Request>(&json.replace("\"alias\"", "\"path\"")).is_err());
        let clear = Request::new("simple", Operation::Auxiliary {
            revision: 1,
            role: "titles".into(),
            choice: None,
            consent: false,
        });
        let wire = serde_json::to_value(clear)?;
        assert_eq!(wire["op"], "auxiliary");
        assert!(wire["choice"].is_null());
        Ok(())
    }

    #[test]
    fn private_request_and_safe_result() -> Result<(), serde_json::Error> {
        let json = r#"{"version":1,"profile":"simple","op":"test","revision":42,"draft":{"alias":"Local","key":"fixture"}}"#;
        let request: Request = serde_json::from_str(json)?;
        assert!(matches!(request.op, Operation::Test { revision: 42, .. }));
        assert!(serde_json::from_str::<Request>(&json.replace("revision", "unknown")).is_err());
        let result = Response {
            version: VERSION,
            event: Event::Result {
                snapshot: Snapshot::default(),
            },
        };
        let value = serde_json::to_value(result)?;
        assert_eq!(value["event"], "result");
        assert_eq!(value["version"], VERSION);
        assert!(!value.to_string().contains("key"));
        Ok(())
    }
}
