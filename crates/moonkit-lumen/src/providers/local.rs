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
const KIND: &str = "local-llm";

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

pub(super) async fn resolve(host: &Host, account: &Account) -> Result<Arc<dyn LlmProvider>> {
    #[cfg(all(unix, feature = "local"))]
    {
        let entry = account.local.as_ref().ok_or(Error::Invalid)?;
        let provider =
            crate::local_models::prepare(&host.profile, &account.provider.id, entry).await?;
        if provider.name() != account.provider.id || provider.id() != entry.id() {
            return Err(Error::Invalid);
        }
        Ok(provider)
    }
    #[cfg(not(all(unix, feature = "local")))]
    {
        let _ = (host, account);
        Err(Error::Unavailable)
    }
}

pub(super) async fn execute(
    host: &Host,
    state: Settings,
    action: LocalAction,
    cancel: &CancellationToken,
    emit: &impl Fn(Event) -> Result<()>,
) -> Result<Snapshot> {
    if !AVAILABLE {
        return Err(Error::Unavailable);
    }
    if matches!(
        action,
        LocalAction::Download { consent: false, .. }
            | LocalAction::Search { consent: false, .. }
            | LocalAction::Remove { consent: false, .. }
    ) {
        return Err(Error::LocalConsent);
    }
    #[cfg(all(unix, feature = "local"))]
    {
        manager::run(host, state, action, cancel, emit).await
    }
    #[cfg(not(all(unix, feature = "local")))]
    {
        let _ = (host, state, cancel, emit);
        Err(Error::Unavailable)
    }
}

#[cfg(test)]
mod tests {
    use {
        super::*,
        crate::{
            protocol::{Model, Operation, Provider},
            providers::credentials::Store,
        },
        uuid::Uuid,
    };

    #[tokio::test]
    async fn local_capability_and_consent_are_checked_before_service_access() -> Result<()> {
        let root = tempfile::tempdir()?;
        let host = Host {
            dir: root.path().join("simple"),
            profile: "simple".into(),
            store: Store::File,
        };
        assert_eq!(host.load()?.snapshot("simple").supports_local, AVAILABLE);
        for action in [
            LocalAction::Download {
                backend: "GGUF".into(),
                id: "org/repo".into(),
                filename: Some("file.gguf".into()),
                consent: false,
            },
            LocalAction::Search {
                backend: "GGUF".into(),
                query: "fixture".into(),
                consent: false,
            },
            LocalAction::Remove {
                id: "model".into(),
                consent: false,
            },
        ] {
            let result = host
                .execute(
                    Operation::Local {
                        revision: 0,
                        action,
                    },
                    &CancellationToken::new(),
                    &|_| Ok(()),
                    None,
                )
                .await;
            assert!(
                matches!(result,Err(Error::LocalConsent) if AVAILABLE)
                    || matches!(result,Err(Error::Unavailable) if !AVAILABLE)
            );
        }
        assert!(host.load()?.accounts.is_empty());
        Ok(())
    }

    #[tokio::test]
    async fn local_pin_is_isolated_from_remote_operations_and_arbitrary_paths() -> Result<()> {
        let root = tempfile::tempdir()?;
        let host = Host {
            dir: root.path().join("simple"),
            profile: "simple".into(),
            store: Store::File,
        };
        let entry = LocalModelEntry::custom_gguf("org/repo", "model.gguf")?;
        let id = Uuid::new_v4().to_string();
        let choice = Uuid::new_v4().to_string();
        let mut state = Settings::default();
        state.accounts.push(Account {
            provider: Provider {
                id: id.clone(),
                kind: KIND.into(),
                enabled: true,
                ready: true,
                endpoint: endpoint(Backend::Gguf).into(),
                models: vec![Model {
                    choice: choice.clone(),
                    id: entry.id().into(),
                    enabled: true,
                    status: "untested".into(),
                    ..Model::default()
                }],
                ..Provider::default()
            },
            local: Some(entry.clone()),
            slot: None,
            oauth: false,
        });
        state.ensure_default();
        let token = CancellationToken::new();
        state = host.commit(state, None, &token).await?;
        let revision = state.revision;
        for op in [
            Operation::Refresh {
                revision,
                id: id.clone(),
            },
            Operation::Remove {
                revision,
                id: id.clone(),
            },
            Operation::Detect {
                revision,
                id: id.clone(),
                billable: true,
                model: None,
            },
            Operation::Tune {
                revision,
                choice: choice.clone(),
                tuning: Default::default(),
            },
        ] {
            assert!(matches!(
                host.execute(op, &token, &|_| Ok(()), None).await,
                Err(Error::Missing)
            ));
        }
        #[cfg(all(unix, feature = "local"))]
        {
            let saved = host.load()?;
            let (account, model) = saved.resolve(Some(&choice))?;
            let validated = account.local.as_ref().ok_or(Error::Missing)?;
            let resolved =
                crate::local_models::resolve(&host.profile, &account.provider.id, validated)?;
            assert_eq!(resolved.name(), id);
            assert_eq!(resolved.id(), model.id);
            assert_eq!(resolved.context_window(), 2048);
            assert_eq!(model.id, entry.id());
        }
        #[cfg(not(all(unix, feature = "local")))]
        {
            let resolved = super::super::resolve_on(host.clone(), Some(&choice)).await;
            assert!(matches!(resolved, Err(Error::Unavailable)));
            assert!(!host.load()?.snapshot("simple").providers[0].ready);
        }
        state.accounts[0].local = Some(serde_json::from_value(
            serde_json::json!({"model_id":entry.id(),"model_path":"/untrusted.gguf"}),
        )?);
        assert!(matches!(state.validate_local(), Err(Error::Invalid)));
        Ok(())
    }
}
