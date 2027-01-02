//! Local registrations use the same profile revisions and opaque choices as
//! network accounts. Validate the canonical source on every load, including
//! after a downgrade or an edit outside the helper. Never allow file paths.
use std::{collections::HashSet, sync::Arc};

use {
    crate::protocol::{Event, LocalAction, Snapshot},
    moonkit_llm::LlmProvider,
    moonkit_provider_setup::{
        CancellationToken,
        local::{Backend, LocalModelEntry},
    },
};

use super::{
    error::{Error, Result},
    settings::{Account, Settings},
    store::Host,
};

#[cfg(all(unix, feature = "local"))]
mod manager;

pub(super) const AVAILABLE: bool = cfg!(all(unix, feature = "local"));
pub(super) const KIND: &str = "local-llm";

pub(super) type Registration = LocalModelEntry;

fn endpoint(backend: Backend) -> &'static str {
    match backend {
        Backend::Gguf => "local://gguf",
        Backend::Mlx => "local://mlx",
    }
}

impl Settings {
    pub(super) fn validate_local(&self) -> Result<()> {
        if !self
            .accounts
            .iter()
            .any(|a| a.local.is_some() || a.provider.kind == KIND)
        {
            return Ok(());
        }
        let mut registered = HashSet::new();
        let mut choices = HashSet::new();
        for account in &self.accounts {
            let p = &account.provider;
            if p.models
                .iter()
                .any(|m| m.choice.is_empty() || !choices.insert(&m.choice))
            {
                return Err(Error::Invalid);
            }
            let Some(info) = &account.local else {
                if p.kind == KIND {
                    return Err(Error::Invalid);
                }
                continue;
            };
            let [model] = p.models.as_slice() else {
                return Err(Error::Invalid);
            };
            info.validate_download_source()
                .map_err(|_| Error::Invalid)?;
            if p.kind != KIND
                || p.endpoint != endpoint(info.backend())
                || p.has_key
                || account.slot.is_some()
                || account.oauth
                || info.id() != model.id
                || !registered.insert(&model.id)
                || !model.tuning.fallbacks.is_empty()
            {
                return Err(Error::Invalid);
            }
        }
        Ok(())
    }
}

#[cfg(all(unix, feature = "local"))]
pub(super) async fn resolve(host: &Host, account: &Account) -> Result<Arc<dyn LlmProvider>> {
    let entry = account.local.as_ref().ok_or(Error::Invalid)?;
    let provider = crate::local_models::prepare(&host.profile, &account.provider.id, entry).await?;
    if provider.name() != account.provider.id || provider.id() != entry.id() {
        return Err(Error::Invalid);
    }
    Ok(provider)
}

#[cfg(not(all(unix, feature = "local")))]
pub(super) async fn resolve(_: &Host, _: &Account) -> Result<Arc<dyn LlmProvider>> {
    Err(Error::Unavailable)
}

#[cfg(all(unix, feature = "local"))]
pub(super) async fn execute(
    host: &Host,
    state: Settings,
    action: LocalAction,
    cancel: &CancellationToken,
    emit: &impl Fn(Event) -> Result<()>,
) -> Result<Snapshot> {
    if matches!(
        action,
        LocalAction::Download { consent: false, .. }
            | LocalAction::Search { consent: false, .. }
            | LocalAction::Remove { consent: false, .. }
    ) {
        return Err(Error::LocalConsent);
    }
    manager::run(host, state, action, cancel, emit).await
}

#[cfg(not(all(unix, feature = "local")))]
pub(super) async fn execute(
    _: &Host,
    _: Settings,
    _: LocalAction,
    _: &CancellationToken,
    _: &impl Fn(Event) -> Result<()>,
) -> Result<Snapshot> {
    Err(Error::Unavailable)
}

#[cfg(test)]
mod tests;
