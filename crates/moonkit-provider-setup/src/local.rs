//! Local setup rules from Moltis gateway/local_llm_setup. The execution host
//! supplies hardware information, owns the cache directory and performs
//! load/unload on its shared inference service.

use {
    base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD},
    serde::{Deserialize, Serialize},
    std::{
        num::NonZeroU64,
        path::{Path, PathBuf},
    },
    url::Url,
};

use {
    crate::{Error, Result},
    moonkit_providers::local::{MLX_MODELS, find_model},
};

// keep-sorted start
#[cfg(feature = "local-models")]
mod cache;
#[cfg(feature = "local-models")]
mod hub;
#[cfg(feature = "local-models")]
mod lifecycle;
// keep-sorted end

#[cfg(feature = "local-models")]
pub use {
    cache::{CachedModel, DownloadProgress, ModelCache},
    hub::{HubResponse, HubTransport, HuggingFace, search_hf},
    lifecycle::{Hardware, LocalModelHost, ModelLifecycleManager, ModelState, UnloadReason},
};

#[derive(Clone, Copy, Default, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "UPPERCASE")]
pub enum Backend {
    #[default]
    Gguf,
    Mlx,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MemoryTier {
    Tiny,
    Small,
    Medium,
    Large,
}

impl MemoryTier {
    #[must_use]
    pub fn for_ram_gb(total: u32) -> Self {
        match total {
            0..=7 => Self::Tiny,
            8..=15 => Self::Small,
            16..=31 => Self::Medium,
            _ => Self::Large,
        }
    }

    /// Prefer the largest model that fits the tier and chosen backend.
    pub fn suggested<'a>(
        &self,
        backend: Backend,
        models: impl IntoIterator<Item = (&'a str, Backend, u32)>,
    ) -> Option<&'a str> {
        let limit = match self {
            Self::Tiny => 4,
            Self::Small => 8,
            Self::Medium => 16,
            Self::Large => u32::MAX,
        };
        models
            .into_iter()
            .filter(|(_, kind, gb)| *kind == backend && *gb <= limit)
            .max_by_key(|(_, _, gb)| *gb)
            .map(|(id, ..)| id)
    }
}

/// Keep the saved format of local-llm.json, including legacy single entries.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(from = "Saved")]
pub struct LocalLlmConfig {
    pub models: Vec<LocalModelEntry>,
}

#[derive(Deserialize)]
#[serde(untagged)]
enum Saved {
    Multiple { models: Vec<LocalModelEntry> },
    Single(LocalModelEntry),
}

impl From<Saved> for LocalLlmConfig {
    fn from(saved: Saved) -> Self {
        match saved {
            Saved::Multiple { models } => Self { models },
            Saved::Single(model) => Self {
                models: vec![model],
            },
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(try_from = "SavedModel", into = "SavedModel")]
pub struct LocalModelEntry {
    model_id: String,
    source: Source,
    pub gpu_layers: u32,
    pub idle_timeout_secs: Option<u64>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum Source {
    Registry(Backend),
    Path(Backend, PathBuf),
    Gguf { repo: String, filename: String },
    Mlx { repo: String },
}

#[derive(Serialize, Deserialize)]
struct SavedModel {
    model_id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    model_path: Option<PathBuf>,
    #[serde(skip_serializing_if = "Option::is_none")]
    hf_repo: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    hf_filename: Option<String>,
    #[serde(default)]
    gpu_layers: u32,
    #[serde(default)]
    backend: Backend,
    #[serde(skip_serializing_if = "Option::is_none")]
    idle_timeout_secs: Option<u64>,
}

impl TryFrom<SavedModel> for LocalModelEntry {
    type Error = Error;

    fn try_from(saved: SavedModel) -> Result<Self> {
        if saved.model_id.trim().is_empty() {
            return Err(Error::InvalidLocalModel);
        }
        let source = match (saved.hf_repo, saved.hf_filename, saved.model_path) {
            (Some(repo), filename, _) => Source::remote(saved.backend, repo, filename)?,
            (None, None, Some(path)) => Source::Path(saved.backend, path),
            (None, None, None) if saved.backend == Backend::Mlx && valid_repo(&saved.model_id) => {
                Source::Mlx {
                    repo: saved.model_id.clone(),
                }
            },
            (None, None, None) => Source::Registry(saved.backend),
            (None, Some(_), _) => return Err(Error::InvalidLocalModel),
        };
        Ok(Self {
            model_id: saved.model_id,
            source,
            gpu_layers: saved.gpu_layers,
            idle_timeout_secs: saved.idle_timeout_secs,
        })
    }
}

impl From<LocalModelEntry> for SavedModel {
    fn from(entry: LocalModelEntry) -> Self {
        let backend = entry.backend();
        let (model_path, hf_repo, hf_filename) = match entry.source {
            Source::Registry(_) => (None, None, None),
            Source::Path(_, path) => (Some(path), None, None),
            Source::Gguf { repo, filename } => (None, Some(repo), Some(filename)),
            Source::Mlx { repo } => (None, Some(repo), None),
        };
        Self {
            model_id: entry.model_id,
            model_path,
            hf_repo,
            hf_filename,
            backend,
            gpu_layers: entry.gpu_layers,
            idle_timeout_secs: entry.idle_timeout_secs,
        }
    }
}

fn valid_component(segment: &str) -> bool {
    // Reject Windows device names on every host so configurations can move
    // between devices without changing the meaning of a cache path.
    let stem = segment
        .split('.')
        .next()
        .unwrap_or_default()
        .trim_end()
        .to_ascii_uppercase();
    let reserved = matches!(stem.as_str(), "AUX" | "CON" | "NUL" | "PRN")
        || stem
            .strip_prefix("COM")
            .or_else(|| stem.strip_prefix("LPT"))
            .is_some_and(|number| {
                matches!(
                    number,
                    "1" | "2" | "3" | "4" | "5" | "6" | "7" | "8" | "9" | "¹" | "²" | "³"
                )
            });
    !reserved
        && !segment.trim().is_empty()
        && !segment.ends_with(['.', ' '])
        && segment.len() <= 255
        && !segment.contains(['?', '*', '"', '<', '>', '|'])
        && !segment.contains(['\\', ':'])
        && !segment.chars().any(char::is_control)
}

fn valid_repo(repo: &str) -> bool {
    repo.split('/').count() == 2
        && repo.split('/').all(|part| {
            valid_component(part)
                && part
                    .bytes()
                    .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'.' | b'_' | b'-'))
        })
}

impl Source {
    fn remote(backend: Backend, repo: String, filename: Option<String>) -> Result<Self> {
        if !valid_repo(&repo) {
            return Err(Error::InvalidLocalModel);
        }
        match (backend, filename) {
            (Backend::Gguf, Some(filename))
                if filename.len() <= 4096
                    && filename.to_ascii_lowercase().ends_with(".gguf")
                    && filename.split('/').all(valid_component) =>
            {
                Ok(Self::Gguf { repo, filename })
            },
            (Backend::Mlx, None) => Ok(Self::Mlx { repo }),
            _ => Err(Error::InvalidLocalModel),
        }
    }
}

impl LocalModelEntry {
    /// Whether both registrations can share loaded weights. Idle eviction
    /// policy belongs to the lifecycle manager and can change during a lease.
    #[must_use]
    pub fn same_load_config(&self, other: &Self) -> bool {
        self.model_id == other.model_id
            && self.source == other.source
            && self.gpu_layers == other.gpu_layers
    }

    /// Resolve one of the provider registry's GGUF or MLX definitions.
    pub fn registered(id: &str, backend: Backend) -> Result<Self> {
        let entry = Self {
            model_id: id.into(),
            source: Source::Registry(backend),
            gpu_layers: 0,
            idle_timeout_secs: None,
        };
        entry.registry_source()?;
        Ok(entry)
    }

    fn registry_source(&self) -> Result<(Source, u32)> {
        if let Some(def) = find_model(self.id()) {
            let source = match self.backend() {
                Backend::Gguf => Source::remote(
                    Backend::Gguf,
                    def.gguf_repo.into(),
                    Some(def.gguf_filename.into()),
                )?,
                Backend::Mlx => Source::remote(
                    Backend::Mlx,
                    def.mlx_repo.ok_or(Error::BackendUnavailable)?.into(),
                    None,
                )?,
            };
            return Ok((source, def.min_ram_gb));
        }
        if self.backend() == Backend::Mlx
            && let Some(def) = MLX_MODELS.iter().find(|m| m.id == self.id())
        {
            return Ok((
                Source::remote(Backend::Mlx, def.repo.into(), None)?,
                def.min_ram_gb,
            ));
        }
        Err(Error::UnknownLocalModel)
    }

    pub fn custom_gguf(repo: &str, filename: &str) -> Result<Self> {
        let source = Source::remote(Backend::Gguf, repo.into(), Some(filename.into()))?;
        let model_id = format!(
            "custom-gguf-{}.{}",
            URL_SAFE_NO_PAD.encode(repo),
            URL_SAFE_NO_PAD.encode(filename)
        );
        Ok(Self {
            model_id,
            source,
            gpu_layers: 0,
            idle_timeout_secs: None,
        })
    }

    pub fn custom_mlx(repo: &str) -> Result<Self> {
        let source = Source::remote(Backend::Mlx, repo.into(), None)?;
        Ok(Self {
            model_id: repo.into(),
            source,
            gpu_layers: 0,
            idle_timeout_secs: None,
        })
    }

    /// Accept only canonical download selections at a process boundary.
    /// Legacy aliases and host-local path overrides require a trusted import.
    pub fn validate_download_source(&self) -> Result<()> {
        let canonical = match &self.source {
            Source::Registry(backend) => Self::registered(self.id(), *backend)?,
            Source::Gguf { repo, filename } => Self::custom_gguf(repo, filename)?,
            Source::Mlx { repo } => Self::custom_mlx(repo)?,
            Source::Path(..) => return Err(Error::InvalidLocalModel),
        };
        if canonical.id() != self.id() {
            return Err(Error::InvalidLocalModel);
        }
        Ok(())
    }

    pub fn id(&self) -> &str {
        &self.model_id
    }

    /// Prefer the catalog label, then the most specific custom source.
    pub fn display_name(&self) -> &str {
        match &self.source {
            Source::Registry(_) => find_model(self.id()).map_or(self.id(), |def| def.display_name),
            Source::Path(_, path) => path
                .file_name()
                .and_then(|part| part.to_str())
                .unwrap_or(self.id()),
            Source::Gguf { filename, .. } => filename,
            Source::Mlx { repo } => repo,
        }
    }

    pub fn backend(&self) -> Backend {
        match self.source {
            Source::Registry(backend) | Source::Path(backend, _) => backend,
            Source::Gguf { .. } => Backend::Gguf,
            Source::Mlx { .. } => Backend::Mlx,
        }
    }

    /// The host must still enforce directory capability and symlink checks.
    pub fn model_path(&self, cache_root: &Path) -> Option<PathBuf> {
        match &self.source {
            Source::Gguf { repo, filename } => {
                Some(cache_root.join("custom").join(repo).join(filename))
            },
            Source::Path(_, path) => Some(path.clone()),
            Source::Registry(_) | Source::Mlx { .. } => None,
        }
    }

    pub fn gguf_url(&self) -> Result<Option<Url>> {
        let Source::Gguf { repo, filename } = &self.source else {
            return Ok(None);
        };
        let mut url = Url::parse("https://huggingface.co").map_err(|_| Error::InvalidLocalModel)?;
        url.path_segments_mut()
            .map_err(|_| Error::InvalidLocalModel)?
            .extend(repo.split('/'))
            .push("resolve")
            .push("main")
            .extend(filename.split('/'));
        Ok(Some(url))
    }

    /// Zero disables idle unloading. Unknown activity never evicts a model.
    /// Ask the host to schedule just this deadline and recheck before unload.
    #[must_use]
    pub fn unload_after(&self, global: Option<u64>, last_activity: NonZeroU64) -> Option<u64> {
        let seconds = NonZeroU64::new(self.idle_timeout_secs.or(global)?)?;
        Some(last_activity.get().saturating_add(seconds.get()))
    }
}

impl LocalLlmConfig {
    /// Return superseded IDs for removal from the host's inference registry.
    pub fn add_model(&mut self, entry: LocalModelEntry) -> Vec<String> {
        let legacy = match &entry.source {
            Source::Gguf { repo, .. } => repo
                .rsplit('/')
                .next()
                .map(|name| format!("custom-{}", name.to_lowercase().replace(' ', "-"))),
            Source::Mlx { .. } | Source::Registry(_) | Source::Path(..) => None,
        };
        let mut removed = Vec::new();
        self.models.retain(|old| {
            if old.model_id == entry.model_id
                || legacy.as_deref() == Some(old.id())
                || (matches!(entry.source, Source::Gguf { .. }) && old.source == entry.source)
            {
                removed.push(old.model_id.clone());
                return false;
            }
            true
        });
        self.models.push(entry);
        removed
    }

    pub fn remove_model(&mut self, id: &str) -> bool {
        let old = self.models.len();
        self.models.retain(|entry| entry.id() != id);
        old != self.models.len()
    }
}

/// Request for the host's authorized Hugging Face discovery transport.
pub fn search_url(backend: Backend, query: &str, limit: usize) -> Result<Url> {
    let mut url =
        Url::parse("https://huggingface.co/api/models").map_err(|_| Error::InvalidLocalModel)?;
    {
        let mut args = url.query_pairs_mut();
        match backend {
            Backend::Mlx => {
                if !query.is_empty() {
                    args.append_pair("search", query);
                }
                args.append_pair("author", "mlx-community");
            },
            Backend::Gguf => {
                args.append_pair("search", format!("{query} gguf").trim());
            },
        }
        args.append_pair("sort", "downloads")
            .append_pair("direction", "-1")
            .append_pair("limit", &limit.clamp(1, 100).to_string());
    }
    Ok(url)
}

#[derive(Debug, Clone, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct HfModelInfo {
    pub id: String,
    #[serde(default)]
    pub downloads: u64,
    #[serde(default)]
    pub likes: u64,
    pub created_at: Option<String>,
    #[serde(default)]
    pub tags: Vec<String>,
}

#[must_use]
pub fn download_progress_percent(downloaded: u64, total: Option<u64>) -> Option<f64> {
    let total = total?;
    if total == 0 {
        return Some(0.0);
    }
    Some((downloaded as f64 / total as f64 * 100.0).min(100.0))
}
