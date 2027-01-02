use {crate::protocol::ModelStatus, std::collections::HashMap};

use {
    crate::protocol::{Draft, Model, Preset, Provider, Snapshot, VERSION},
    moonkit_provider_setup::{
        AuthType, known_providers, normalize_base_url, normalize_model_list,
        normalize_provider_name,
    },
    serde::{Deserialize, Serialize},
    uuid::Uuid,
};

use super::{
    availability::Availability,
    error::{Error, Result},
};

#[derive(Serialize, Deserialize)]
pub(super) struct Settings {
    #[serde(skip)]
    pub policy: super::Policy,
    pub version: u8,
    pub revision: u64,
    pub accounts: Vec<Account>,
    #[serde(default, skip_serializing_if = "Availability::is_empty")]
    pub availability: Availability,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub pins: Vec<super::auxiliary::Pin>,
    pub default_choice: Option<String>,
    // Removing a local default must never implicitly transfer the next
    // conversation to an existing network provider.
    #[serde(default)]
    pub selection_required: bool,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            policy: Default::default(),
            version: VERSION,
            revision: 0,
            accounts: Vec::new(),
            availability: Availability::default(),
            pins: Vec::new(),
            default_choice: None,
            selection_required: false,
        }
    }
}

#[derive(Clone, Serialize, Deserialize)]
pub(super) struct Account {
    pub provider: Provider,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub local: Option<super::local::Registration>,
    pub slot: Option<Uuid>,
    pub oauth: bool,
}

pub(super) fn catalog() -> Vec<Preset> {
    let custom = Preset {
        kind: "custom".into(),
        name: "OpenAI compatible".into(),
        endpoint: String::new(),
        auth: "optional_key".into(),
        available: true,
        supports_oauth: false,
    };
    std::iter::once(custom)
        .chain(known_providers().into_iter().map(|item| {
            let endpoint = item.api_root().unwrap_or_default().to_owned();
            Preset {
                kind: item.name.into(),
                name: item.display_name.into(),
                endpoint,
                auth: if item.key_optional {
                    "optional_key"
                } else {
                    item.auth_type.as_str()
                }
                .into(),
                available: item.auth_type != AuthType::Local,
                supports_oauth: item.supports_oauth(),
            }
        }))
        .collect()
}

fn valid_text(s: &str, max: usize) -> bool {
    !s.trim().is_empty() && s.len() <= max && !s.chars().any(char::is_control)
}

impl Account {
    pub(super) fn draft(
        draft: Draft,
        previous: Option<&Self>,
        oauth: bool,
        has_new_key: bool,
    ) -> Result<Self> {
        let kind = normalize_provider_name(&draft.kind).unwrap_or_else(|| "custom".into());
        let preset = catalog()
            .into_iter()
            .find(|p| p.kind == kind && p.available)
            .ok_or(Error::Unavailable)?;
        let input = if draft.endpoint.trim().is_empty() {
            &preset.endpoint
        } else {
            &draft.endpoint
        };
        if !valid_text(&draft.alias, 128)
            || !valid_text(input, 2048)
            || draft.models.iter().any(|m| !valid_text(m, 512))
        {
            return Err(Error::Invalid);
        }
        let endpoint = normalize_base_url(input).map_err(|_| Error::Invalid)?;
        let same = previous.filter(|a| a.provider.kind == kind && a.provider.endpoint == endpoint);
        let keep = same.filter(|a| a.provider.ready && !oauth && !has_new_key);
        let slot = keep.and_then(|a| a.slot);
        let oauth = oauth || keep.is_some_and(|a| a.oauth);
        // Existing Copilot grants may be bound to an enterprise origin.
        // A new draft may only request the preset. The grant sets its origin.
        let retained_origin = kind == "github-copilot" && same.is_some_and(|old| old.oauth);
        if oauth && (!preset.supports_oauth || (endpoint != preset.endpoint && !retained_origin)) {
            return Err(Error::Invalid);
        }
        if preset.auth == "oauth" && !oauth {
            return Err(Error::NeedsKey);
        }
        if !oauth
            && !has_new_key
            && slot.is_none()
            && (preset.auth == "api-key" || previous.is_some_and(|a| a.slot.is_some()))
        {
            return Err(Error::NeedsKey);
        }
        let id = previous.map_or_else(|| Uuid::new_v4().to_string(), |a| a.provider.id.clone());
        let mut models = same.map(|a| a.provider.models.clone()).unwrap_or_default();
        // A pin authorizes a particular grant, even when an account is
        // replaced at the same URL with exactly the same model IDs.
        if keep.is_none() {
            Self::reset_grant(&mut models);
        }
        let provider = Provider {
            id,
            kind,
            alias: draft.alias.trim().into(),
            endpoint,
            enabled: previous.is_none_or(|a| a.provider.enabled || !a.provider.ready),
            ready: true,
            has_key: slot.is_some() || has_new_key || oauth,
            manual: normalize_model_list(draft.models),
            models,
        };
        Ok(Self {
            provider,
            local: None,
            slot,
            oauth,
        })
    }

    pub(super) fn reset_grant(models: &mut [Model]) {
        for model in models {
            model.choice = Uuid::new_v4().to_string();
            model.tuning.fallbacks.clear();
            model.status = ModelStatus::Untested;
            model.reason = None;
        }
    }

    pub(super) fn update_models(
        &mut self,
        advertised: Vec<moonkit_providers::DiscoveredModel>,
        key: Option<&str>,
    ) -> Result<()> {
        if advertised.is_empty() {
            return Err(Error::Missing);
        }
        if advertised.len() > 4096 {
            return Err(Error::TooLarge);
        }
        let mut old: HashMap<_, _> = self
            .provider
            .models
            .drain(..)
            .map(|m| (m.id.clone(), m))
            .collect();
        for item in advertised {
            let id = item.id.as_str();
            if !valid_text(id, 512) || key.is_some_and(|key| id.contains(key)) {
                return Err(Error::Invalid);
            }
            let mut model = old.remove(id).unwrap_or_else(|| Model {
                id: id.into(),
                choice: Uuid::new_v4().to_string(),
                status: ModelStatus::Untested,
                enabled: true,
                ..Model::default()
            });
            model.advertised_context = item
                .capabilities
                .map(|c| c.context_window)
                .filter(|w| (1..=10_000_000).contains(w));
            self.provider.models.push(model);
        }
        self.provider.models.sort_by_key(|m| !m.favorite);
        Ok(())
    }

    pub(super) fn usable(&self) -> impl Iterator<Item = &Model> {
        let p = &self.provider;
        p.models.iter().filter(move |m| {
            p.enabled && p.ready && m.enabled && m.status != ModelStatus::Unsupported
        })
    }
}

impl Settings {
    pub(super) fn snapshot(&self, profile: &str) -> Snapshot {
        Snapshot {
            catalog: catalog(),
            ..self.worker_snapshot(profile)
        }
    }

    /// Routing and revision checks never need the settings preset picker.
    pub(super) fn worker_snapshot(&self, profile: &str) -> Snapshot {
        Snapshot {
            imports: Vec::new(),
            auxiliary: Some(self.auxiliary(profile)),
            supports_routing: true,
            supports_local: super::local::AVAILABLE,
            local: None,
            profile: profile.into(),
            revision: self.revision,
            providers: self
                .accounts
                .iter()
                .map(|account| {
                    let mut provider = account.provider.clone();
                    if account.local.is_some() && !super::local::AVAILABLE {
                        provider.ready = false;
                    }
                    provider
                })
                .collect(),
            catalog: Vec::new(),
            default_choice: self.default_choice.clone(),
        }
    }

    pub(super) fn check(&self, revision: u64) -> Result<()> {
        if self.revision != revision {
            return Err(Error::Stale);
        }
        Ok(())
    }

    pub(super) fn account(&self, id: &str) -> Result<&Account> {
        self.accounts
            .iter()
            .find(|a| a.provider.id == id && a.local.is_none())
            .ok_or(Error::Missing)
    }

    pub(super) fn account_mut(&mut self, id: &str) -> Result<&mut Account> {
        self.accounts
            .iter_mut()
            .find(|a| a.provider.id == id && a.local.is_none())
            .ok_or(Error::Missing)
    }

    pub(super) fn resolve(&self, choice: Option<&str>) -> Result<(&Account, &Model)> {
        let choice = choice
            .or(self.default_choice.as_deref())
            .ok_or(Error::Missing)?;
        self.accounts
            .iter()
            .find_map(|a| a.usable().find(|m| m.choice == choice).map(|m| (a, m)))
            .ok_or(Error::Missing)
    }

    pub(super) fn ensure_default(&mut self) {
        if self.selection_required || self.resolve(None).is_ok() {
            return;
        }
        self.default_choice = self
            .accounts
            .iter()
            .flat_map(Account::usable)
            .next()
            .map(|m| m.choice.clone());
    }
}
