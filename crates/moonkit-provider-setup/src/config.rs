//! Pure settings merge and credential resolution. Only the host can supply
//! approved environment variables, legacy files or scoped secret-store values.

use std::collections::{HashMap, HashSet};

use {
    moonkit_llm::{ProviderEntry, ProvidersConfig},
    moonkit_providers::raw_model_id,
    secrecy08::{ExposeSecret, Secret},
    serde::{Deserialize, Deserializer},
    url::Url,
};

use crate::{
    AuthType, Error, KnownProvider, Result, known_provider, known_providers, normalize_base_url,
    normalize_provider_name,
};

/// Legacy Moltis provider_keys.json entry. Import-only, to prevent serializing
/// keys back into preferences.
#[derive(Default, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct ProviderConfig {
    pub api_key: Option<Secret<String>>,
    pub base_url: Option<String>,
    #[serde(alias = "model", deserialize_with = "models")]
    pub models: Vec<String>,
    pub display_name: Option<String>,
}

fn models<'de, D: Deserializer<'de>>(deserializer: D) -> Result<Vec<String>, D::Error> {
    #[derive(Deserialize)]
    #[serde(untagged)]
    enum Models {
        One(String),
        Many(Vec<String>),
    }
    let ids = match Option::<Models>::deserialize(deserializer)? {
        Some(Models::One(id)) => vec![id],
        Some(Models::Many(ids)) => ids,
        None => Vec::new(),
    };
    Ok(normalize_model_list(ids))
}

/// Keep preferred model order, dropping duplicate IDs and legacy namespaces.
pub fn normalize_model_list(models: impl IntoIterator<Item = String>) -> Vec<String> {
    let mut seen = HashSet::new();
    models
        .into_iter()
        .filter_map(|id| {
            let raw = raw_model_id(id.trim()).trim();
            if raw.is_empty() || !seen.insert(raw.to_owned()) {
                return None;
            }
            Some(raw.to_owned())
        })
        .collect()
}

fn nonempty(key: &Secret<String>) -> bool {
    !key.expose_secret().trim().is_empty()
}

/// Merge a host-authorized saved profile into explicit settings. Current
/// configuration wins, saved preferred models precede configured models.
/// A key never migrates to a different API root during a merge.
pub fn config_with_saved_keys(
    base: &ProvidersConfig,
    saved: &HashMap<String, ProviderConfig>,
    local_ids: &[String],
) -> Result<ProvidersConfig> {
    let mut config = base.clone();
    for (name, old) in saved {
        let entry = config.providers.entry(name.clone()).or_default();
        let default = known_provider(name).and_then(|p| p.default_base_url);
        let previous = old
            .base_url
            .as_deref()
            .or(default)
            .map(normalize_base_url)
            .transpose()?;
        if entry.api_key.as_ref().is_some_and(nonempty)
            && entry.base_url.is_none()
            && default.is_none()
        {
            return Err(Error::WrongDestination);
        }
        let explicit = entry
            .base_url
            .as_deref()
            .or_else(|| entry.api_key.as_ref().filter(|s| nonempty(s)).and(default))
            .map(normalize_base_url)
            .transpose()?;
        if explicit.is_some() && explicit != previous {
            continue;
        }
        if entry.api_key.as_ref().is_none_or(|s| !nonempty(s))
            && old.api_key.as_ref().is_some_and(nonempty)
        {
            if previous.is_none() {
                return Err(Error::WrongDestination);
            }
            entry.api_key = old.api_key.clone();
        }
        if old.base_url.is_some() {
            entry.base_url = previous;
        }
        if entry.alias.is_none() {
            entry.alias.clone_from(&old.display_name);
        }
        entry.models = normalize_model_list(old.models.iter().chain(&entry.models).cloned());
    }
    if !local_ids.is_empty() {
        config.local_models = normalize_model_list(local_ids.to_vec());
        let name = if config.providers.contains_key("local-llm") {
            "local-llm"
        } else {
            "local"
        };
        let local = config.providers.entry(name.into()).or_default();
        if local.models.is_empty() {
            local.models.clone_from(&config.local_models);
        }
    }
    Ok(config)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum KeySource {
    Config,
    Store,
    Environment(&'static str),
    GenericEnvironment {
        selector: &'static str,
        key: &'static str,
    },
}

/// Receives the normalized API destination and instance together. Implement
/// this over a profile-scoped view of explicitly granted credentials only.
/// Returning None means missing. A store error must abort resolution.
pub trait CredentialHost {
    fn key(&self, instance: &str, base_url: &str) -> Result<Option<Secret<String>>>;

    /// Whether the profile already has a grant for the built-in provider.
    fn has_oauth(&self, _kind: &str) -> Result<bool> {
        Ok(false)
    }

    /// Whether a separate CLI profile can be offered for explicit import.
    fn has_codex_import(&self) -> Result<bool> {
        Ok(false)
    }

    /// Return only values the host has authorized for import. Apply runtime
    /// overrides before ambient values. Default is no environment access.
    fn environment(&self, _name: &str) -> Option<Secret<String>> {
        None
    }
}

/// Resolve an API key from explicit configuration, then host store, then
/// provider-specific and generic environment variables. A non-default API
/// destination may only use an explicit or host-scoped key.
pub fn resolve_api_key(
    instance: &str,
    kind: &str,
    entry: &ProviderEntry,
    host: &impl CredentialHost,
) -> Result<Option<(KeySource, Secret<String>)>> {
    let known = known_provider(kind);
    let preset = known.and_then(|p| p.default_base_url);
    let base = normalize_base_url(
        entry
            .base_url
            .as_deref()
            .or(preset)
            .ok_or(Error::InvalidBaseUrl)?,
    )?;
    if let Some(value) = entry.api_key.as_ref().filter(|s| nonempty(s)) {
        return Ok(Some((KeySource::Config, value.clone())));
    }
    if let Some(value) = host.key(instance, &base)?.filter(nonempty) {
        return Ok(Some((KeySource::Store, value)));
    }
    let Some(provider) =
        known.filter(|p| p.auth_type == AuthType::ApiKey && p.default_base_url == Some(&base))
    else {
        return Ok(None);
    };
    if let Some(key) = provider.env_key
        && let Some(value) = host.environment(key).filter(nonempty)
    {
        return Ok(Some((KeySource::Environment(key), value)));
    }
    let lookup = |name| {
        host.environment(name)
            .filter(nonempty)
            .map(|value| (name, value))
    };
    let Some((selector, selected)) = ["MOLTIS_PROVIDER", "PROVIDER"].into_iter().find_map(lookup)
    else {
        return Ok(None);
    };
    if normalize_provider_name(selected.expose_secret()).as_deref() != Some(provider.name) {
        return Ok(None);
    }
    Ok(["MOLTIS_API_KEY", "API_KEY"]
        .into_iter()
        .find_map(lookup)
        .map(|(key, value)| (KeySource::GenericEnvironment { selector, key }, value)))
}

/// Use the configured display order and honor the local alias.
pub fn offered_providers(config: &ProvidersConfig) -> Vec<KnownProvider> {
    if config.offered.is_empty() {
        return known_providers();
    }
    let mut seen = HashSet::new();
    config
        .offered
        .iter()
        .filter_map(|name| known_provider(name))
        .filter(|p| seen.insert(p.name))
        .collect()
}

/// Reuse the shortest matching custom ID, otherwise derive a unique one.
pub fn custom_provider_name(input: &str, config: &ProvidersConfig) -> Result<String> {
    let base = normalize_base_url(input)?;
    if let Some(name) = config
        .providers
        .iter()
        .filter(|(name, entry)| {
            name.starts_with("custom-")
                && entry
                    .base_url
                    .as_deref()
                    .and_then(|url| normalize_base_url(url).ok())
                    .as_deref()
                    == Some(&base)
        })
        .map(|(name, _)| name)
        .min_by_key(|name| (name.len(), *name))
    {
        return Ok(name.clone());
    }
    let url = Url::parse(&base).map_err(|_| Error::InvalidBaseUrl)?;
    let host = url.host_str().ok_or(Error::InvalidBaseUrl)?;
    let slug = host
        .strip_prefix("api.")
        .unwrap_or(host)
        .trim_matches(['[', ']'])
        .replace(['.', ':'], "-");
    let name = format!("custom-{slug}");
    let mut candidate = name.clone();
    let mut index = 2_u64;
    while config.providers.contains_key(&candidate) {
        candidate = format!("{name}-{index}");
        index += 1;
    }
    Ok(candidate)
}

/// Evidence supplied to the setup UI. A candidate is never automatically
/// imported or considered a working connection.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CredentialSource {
    ApiKey(KeySource),
    OAuth,
    CodexCli,
    LocalModels,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AutoDetectedProviderSource {
    pub provider: &'static str,
    pub source: CredentialSource,
}

/// Inspect only the profile and import sources authorized by the host.
/// Call on a worker if the host implementation reads its secret store.
/// The preferred API key and any independent sign-in choices are reported
/// separately. No token, path, account ID or key value is returned.
pub fn detect_provider_sources(
    config: &ProvidersConfig,
    host: &impl CredentialHost,
) -> Result<Vec<AutoDetectedProviderSource>> {
    let mut found = Vec::new();
    for provider in offered_providers(config) {
        let mut add = |source| {
            found.push(AutoDetectedProviderSource {
                provider: provider.name,
                source,
            })
        };
        if provider.auth_type == AuthType::ApiKey {
            let default = ProviderEntry::default();
            let entry = config.get(provider.name).unwrap_or(&default);
            if let Some((source, _)) = resolve_api_key(provider.name, provider.name, entry, host)? {
                add(CredentialSource::ApiKey(source));
            }
        }
        if provider.supports_oauth() && host.has_oauth(provider.name)? {
            add(CredentialSource::OAuth);
        }
        if provider.name == "openai-codex" && host.has_codex_import()? {
            add(CredentialSource::CodexCli);
        }
        if provider.auth_type == AuthType::Local && !config.local_models.is_empty() {
            add(CredentialSource::LocalModels);
        }
    }
    Ok(found)
}
