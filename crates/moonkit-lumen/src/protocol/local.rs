//! Host-scoped local inference management. The host owns cache locations.
use serde::{Deserialize, Serialize};

#[derive(Clone, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum LocalAction {
    Status,
    Search {
        backend: String,
        query: String,
        consent: bool,
    },
    Download {
        backend: String,
        /// A registry ID or Hugging Face repository.
        id: String,
        /// Required only for GGUF repositories outside the registry.
        filename: Option<String>,
        consent: bool,
    },
    Load {
        id: String,
    },
    Unload {
        id: String,
    },
    Remove {
        id: String,
        consent: bool,
    },
    Settings {
        id: String,
        gpu_layers: u32,
        idle_timeout_secs: Option<u64>,
    },
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct LocalState {
    pub total_ram_gb: u32,
    pub backends: Vec<String>,
    pub suggestions: Vec<LocalSuggestion>,
    pub results: Vec<LocalSearchResult>,
    pub models: Vec<LocalModel>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct LocalSuggestion {
    pub id: String,
    pub backend: String,
    pub name: String,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct LocalSearchResult {
    pub id: String,
    pub downloads: u64,
    pub likes: u64,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct LocalModel {
    pub id: String,
    pub backend: String,
    pub name: String,
    pub state: String,
    pub bytes: u64,
    pub gpu_layers: u32,
    pub idle_timeout_secs: Option<u64>,
}
