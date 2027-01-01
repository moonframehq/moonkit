//! Per-instance discovery and visibility. A listing adds candidates. Only an
//! explicit probe or successful inference establishes account support.

use std::collections::{HashMap, HashSet};

use {
    moonkit_llm::{ProviderEntry, ReasoningEffort},
    moonkit_providers::{
        DiscoveredModel, ModelCapabilities, ModelInfo, catalogs::fallback_models,
        is_chat_capable_model, merge_discovered_with_fallback_catalog,
        merge_preferred_and_discovered_models, namespaced_model_id, raw_model_id,
        split_reasoning_suffix,
    },
    serde::{Deserialize, Serialize},
};

use crate::normalize_model_list;

/// Merge a cached or advertised list with manual choices and static metadata.
/// An empty list uses the provider's untested fallback catalog. Do not use
/// fallback results as validation of a failed credential.
pub fn model_candidates(
    kind: &str,
    entry: &ProviderEntry,
    advertised: Vec<DiscoveredModel>,
) -> Vec<DiscoveredModel> {
    // Cached catalogs may predate validation of the instance separator.
    let mut advertised = advertised;
    advertised.retain(|model| !model.id.contains("::"));
    let available = merge_discovered_with_fallback_catalog(advertised, fallback_models(kind));
    let manual = normalize_model_list(entry.models.clone());
    let mut models = merge_preferred_and_discovered_models(manual, available);
    for model in &mut models {
        if let Some(window) = entry
            .model_overrides
            .get(&model.id)
            .and_then(|o| o.context_window)
            .filter(|w| (1..=10_000_000).contains(w))
        {
            let caps = model
                .capabilities
                .get_or_insert_with(|| ModelCapabilities::infer(&model.id));
            caps.context_window = window;
        }
    }
    models
}

/// The host owns persistence. Use namespaced model IDs for every operation.
#[derive(Default, Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(default)]
pub struct DisabledModelsStore {
    disabled: HashSet<String>,
    unsupported: HashMap<String, UnsupportedModelInfo>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct UnsupportedModelInfo {
    pub detail: String,
    pub provider: Option<String>,
    pub updated_at_ms: u64,
}

impl DisabledModelsStore {
    pub fn disable(&mut self, model: &str) -> bool {
        self.disabled.insert(model.into())
    }

    pub fn enable(&mut self, model: &str) -> bool {
        self.disabled.remove(model)
    }

    #[must_use]
    pub fn is_disabled(&self, model: &str) -> bool {
        self.disabled.contains(model)
    }

    /// All reasoning levels at one instance share an account access verdict.
    pub fn mark_unsupported(&mut self, model: &str, info: UnsupportedModelInfo) -> bool {
        let id = split_reasoning_suffix(model).0;
        if self
            .unsupported
            .get(id)
            .is_some_and(|old| old.detail == info.detail && old.provider == info.provider)
        {
            return false;
        }
        self.unsupported.insert(id.into(), info);
        true
    }

    pub fn clear_unsupported(&mut self, model: &str) -> bool {
        self.unsupported
            .remove(split_reasoning_suffix(model).0)
            .is_some()
    }

    #[must_use]
    pub fn unsupported_info(&self, model: &str) -> Option<&UnsupportedModelInfo> {
        self.unsupported.get(split_reasoning_suffix(model).0)
    }

    /// Filter the picker without deleting hidden or untested settings rows.
    /// Pass None for no age cutoff, or Unix seconds for the oldest creation
    /// date to include. Manual preferences and undated models are exempt.
    pub fn visible_models(
        &self,
        instance: &str,
        entry: &ProviderEntry,
        candidates: Vec<DiscoveredModel>,
        oldest: Option<i64>,
    ) -> Vec<DiscoveredModel> {
        if !entry.enabled {
            return Vec::new();
        }
        let preferred: HashSet<_> = entry
            .models
            .iter()
            .map(|m| raw_model_id(m.trim()))
            .collect();
        candidates
            .into_iter()
            .filter(|m| {
                if m.id.contains("::") {
                    return false;
                }
                let key = namespaced_model_id(instance, &m.id);
                if self.is_disabled(&key)
                    || self.unsupported_info(&key).is_some()
                    || !is_chat_capable_model(&m.id)
                {
                    return false;
                }
                preferred.contains(m.id.as_str())
                    || oldest
                        .zip(m.created_at)
                        .is_none_or(|(cutoff, ts)| ts >= cutoff)
            })
            .collect()
    }
}

/// Refresh an authorized endpoint. Validation errors remain errors even
/// when a preset has static models. For offline display call model_candidates.
#[cfg(feature = "network")]
pub async fn discover_models(
    endpoint: &moonkit_providers::Endpoint,
    kind: &str,
    entry: &ProviderEntry,
    cancel: &crate::CancellationToken,
) -> crate::Result<Vec<DiscoveredModel>> {
    if cancel.is_cancelled() {
        return Err(crate::Error::Cancelled);
    }
    if !entry.enabled {
        return Ok(Vec::new());
    }
    if !entry.fetch_models {
        return Ok(model_candidates(kind, entry, Vec::new()));
    }
    tokio::select! {
        biased;
        () = cancel.cancelled() => Err(crate::Error::Cancelled),
        result = endpoint.discover() => Ok(model_candidates(kind, entry, result?)),
    }
}

/// Expand the picker only. Do not feed the synthetic reasoning variants
/// back into discovery or billable detection.
pub fn with_reasoning_variants(models: impl IntoIterator<Item = ModelInfo>) -> Vec<ModelInfo> {
    let mut expanded = Vec::new();
    for model in models {
        if !model.capabilities.reasoning || split_reasoning_suffix(&model.id).1.is_some() {
            expanded.push(model);
            continue;
        }
        expanded.push(model.clone());
        for effort in ReasoningEffort::ALL {
            let level = effort.as_str();
            expanded.push(ModelInfo {
                id: format!("{}@reasoning-{level}", model.id),
                display_name: format!("{} ({level} reasoning)", model.display_name),
                recommended: false,
                ..model.clone()
            });
        }
    }
    expanded
}

fn normalize_model_key(value: &str) -> String {
    let mut normalized = String::with_capacity(value.len());
    let mut separator = false;
    for ch in value.chars() {
        if !ch.is_ascii_alphanumeric() {
            separator = true;
            continue;
        }
        if separator && !normalized.is_empty() {
            normalized.push(' ');
        }
        separator = false;
        normalized.push(ch.to_ascii_lowercase());
    }
    normalized
}

/// Stable Moltis picker order. Full IDs take precedence over raw IDs and
/// display names. A subscription wins a display-name tie.
pub fn prioritize_models(models: &mut [ModelInfo], priority: &[String]) {
    let mut order = HashMap::new();
    for (idx, key) in priority.iter().enumerate() {
        let normalized = normalize_model_key(key);
        if !normalized.is_empty() {
            order.entry(normalized).or_insert(idx);
        }
    }
    models.sort_by_cached_key(|model| {
        let rank = [
            model.id.as_str(),
            raw_model_id(&model.id),
            &model.display_name,
        ]
        .into_iter()
        .find_map(|key| order.get(&normalize_model_key(key)).copied())
        .unwrap_or(usize::MAX);
        (
            rank,
            model.display_name.to_lowercase(),
            !matches!(model.provider.as_str(), "openai-codex" | "github-copilot"),
        )
    });
}
