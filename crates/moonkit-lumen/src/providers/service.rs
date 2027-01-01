//! Settings operations run in a single-use helper, independently of chats.

use {
    crate::protocol::{Event, Operation, Snapshot},
    moonkit_llm::{Error as ModelError, ReasoningEffort},
    moonkit_provider_setup::{
        CancellationToken, Error as SetupError, ProbeOutcome, ProbeRunner, ProbeTarget,
        discover_models, model_candidates,
    },
    moonkit_providers::Error as ProviderError,
    secrecy::{ExposeSecret, SecretString},
    uuid::Uuid,
};

use super::{
    auth::Access,
    error::{Error, Result},
    limits::Permit,
    settings::Account,
    store::Host,
};

fn check_cancel(cancel: &CancellationToken) -> Result<()> {
    if cancel.is_cancelled() {
        return Err(Error::Cancelled);
    }
    Ok(())
}

impl Host {
    pub(super) async fn execute(
        &self,
        op: Operation,
        cancel: &CancellationToken,
        emit: &impl Fn(Event) -> Result<()>,
        callback: Option<super::Callback>,
    ) -> Result<Snapshot> {
        check_cancel(cancel)?;
        let mut state = self.load()?;
        let mut new_key = None;
        let preview = matches!(op, Operation::Test { .. });
        let manual = matches!(op, Operation::OauthManual { .. });
        if manual != callback.is_some() {
            return Err(Error::Protocol);
        }
        let login = manual || matches!(op, Operation::Oauth { .. });
        match op {
            Operation::Snapshot => return Ok(state.snapshot(&self.profile)),
            Operation::Auxiliary {
                revision,
                role,
                choice,
                consent,
            } => {
                state.check(revision)?;
                state.set_auxiliary(&self.profile, &role, choice, consent)?;
            },
            Operation::Import {
                revision,
                source,
                kind,
                audience,
                alias,
                consent,
            } => {
                state.check(revision)?;
                let (mut account, key) =
                    super::imports::approved(&kind, &source, &audience, alias, consent)?;
                check_cancel(cancel)?;
                self.load()?.check(revision)?;
                let access = account.connect(Some(&key))?;
                account
                    .discover(access, cancel, emit, || self.load()?.check(revision))
                    .await?;
                account.slot = Some(Uuid::new_v4());
                new_key = Some((account.provider.id.clone(), key));
                state.accounts.push(account);
            },
            Operation::Local { revision, action } => {
                state.check(revision)?;
                return super::local::execute(self, state, action, cancel, emit).await;
            },
            Operation::Test {
                revision,
                mut draft,
            }
            | Operation::Save {
                revision,
                mut draft,
            }
            | Operation::OauthManual {
                revision,
                mut draft,
            }
            | Operation::Oauth {
                revision,
                mut draft,
            } => {
                state.check(revision)?;
                let key = draft.key.take().map(SecretString::from);
                if let Some(key) = key.as_ref() {
                    let raw = key.expose_secret();
                    if raw.is_empty()
                        || raw.trim() != raw
                        || raw.len() > crate::providers::credentials::LIMIT
                        || raw.chars().any(char::is_control)
                        || draft.endpoint.contains(raw)
                        || draft.alias.contains(raw)
                    {
                        return Err(Error::Invalid);
                    }
                }
                if login && key.is_some() {
                    return Err(Error::Invalid);
                }
                let old = draft
                    .id
                    .as_deref()
                    .map(|id| state.account(id))
                    .transpose()?;
                let mut account = Account::draft(draft, old, login, key.is_some())?;
                let key = if login {
                    Some(
                        account
                            .login(cancel, emit, callback, || self.load()?.check(revision))
                            .await?,
                    )
                } else {
                    key
                };
                let access = if let Some(key) = key {
                    let access = account.connect(Some(&key))?;
                    account.slot = Some(Uuid::new_v4());
                    new_key = Some((account.provider.id.clone(), key));
                    access
                } else {
                    self.endpoint(&account, revision, cancel).await?
                };
                check_cancel(cancel)?;
                account
                    .discover(access, cancel, emit, || self.load()?.check(revision))
                    .await?;
                if old.is_some() {
                    let id = account.provider.id.clone();
                    *state.account_mut(&id)? = account;
                } else {
                    state.accounts.push(account);
                }
            },
            Operation::Refresh { revision, id } => {
                state.check(revision)?;
                let account = state.account_mut(&id)?;
                let access = self.endpoint(account, revision, cancel).await?;
                account
                    .discover(access, cancel, emit, || self.load()?.check(revision))
                    .await?;
            },
            Operation::Detect {
                revision,
                id,
                billable,
                model,
            } => {
                state.check(revision)?;
                if !billable {
                    return Err(Error::NeedsConsent);
                }
                let account = state.account(&id)?;
                let p = &account.provider;
                if !p.enabled
                    || !p.ready
                    || !p
                        .models
                        .iter()
                        .any(|m| model.as_ref().map_or(m.enabled, |id| *id == m.id))
                {
                    return Err(Error::Missing);
                }
                // Hold both reservations through the atomic result merge.
                let mut permit = Permit::acquire(self, account, revision)?;
                self.load()?.check(revision)?;
                let access = self.endpoint(account, revision, cancel).await?;
                let outcomes = account
                    .detect(access, model.as_deref(), cancel, emit, &mut permit)
                    .await?;
                let batch = super::availability::Batch {
                    revision,
                    instance: id,
                    outcomes,
                    retry_at: permit.retry_at,
                };
                return Ok(self
                    .commit_probes(batch, cancel)
                    .await?
                    .snapshot(&self.profile));
            },
            Operation::Enable {
                revision,
                id,
                enabled,
            } => {
                state.check(revision)?;
                let p = &mut state.account_mut(&id)?.provider;
                if enabled && !p.ready {
                    return Err(Error::NeedsKey);
                }
                p.enabled = enabled;
            },
            Operation::SignOut { revision, id } => {
                state.check(revision)?;
                let account = state.account_mut(&id)?;
                Account::reset_grant(&mut account.provider.models);
                account.slot = None;
                account.provider.has_key = false;
                account.provider.ready = false;
                account.provider.enabled = false;
            },
            Operation::Remove { revision, id } => {
                state.check(revision)?;
                state.account(&id)?;
                state.accounts.retain(|a| a.provider.id != id);
            },
            Operation::Select { revision, choice } => {
                state.check(revision)?;
                let (account, _) = state.resolve(Some(&choice))?;
                if account.local.is_some() && !super::local::AVAILABLE {
                    return Err(Error::Unavailable);
                }
                state.selection_required = false;
                state.default_choice = Some(choice);
            },
            Operation::Tune {
                revision,
                choice,
                tuning,
            } => {
                state.check(revision)?;
                state.validate_route(&choice, &tuning.fallbacks)?;
                let p = state
                    .accounts
                    .iter_mut()
                    .filter(|a| a.local.is_none())
                    .map(|a| &mut a.provider)
                    .find(|p| p.models.iter().any(|m| m.choice == choice))
                    .ok_or(Error::Missing)?;
                super::tuning::validate(&p.kind, &tuning)?;
                let model = p
                    .models
                    .iter_mut()
                    .find(|m| m.choice == choice)
                    .ok_or(Error::Missing)?;
                // Changing destinations alone does not change model access.
                model.tuning.fallbacks.clone_from(&tuning.fallbacks);
                if model.tuning != tuning {
                    model.tuning = tuning;
                    model.status = "untested".into();
                    model.reason = None;
                }
            },
            Operation::Model {
                revision,
                choice,
                enabled,
                favorite,
                reasoning,
            } => {
                state.check(revision)?;
                if let Some(value) = &reasoning {
                    ReasoningEffort::try_from(value.as_str()).map_err(|_| Error::Invalid)?;
                }
                let account = state
                    .accounts
                    .iter_mut()
                    .find(|a| {
                        a.local.is_none() && a.provider.models.iter().any(|m| m.choice == choice)
                    })
                    .ok_or(Error::Missing)?;
                let models = &mut account.provider.models;
                let model = models
                    .iter_mut()
                    .find(|m| m.choice == choice)
                    .ok_or(Error::Missing)?;
                model.enabled = enabled;
                model.favorite = favorite;
                model.reasoning = reasoning;
                models.sort_by_key(|m| !m.favorite);
            },
        }
        check_cancel(cancel)?;
        state.clear_stale_routes()?;
        state.ensure_default();
        if preview {
            self.load()?.check(state.revision)?;
        } else {
            state = self.commit(state, new_key, cancel).await?;
        }
        Ok(state.snapshot(&self.profile))
    }
}

impl Account {
    async fn discover(
        &mut self,
        access: Access,
        cancel: &CancellationToken,
        emit: &impl Fn(Event) -> Result<()>,
        current: impl FnOnce() -> Result<()>,
    ) -> Result<()> {
        emit(Event::Progress {
            message: "Checking provider and listing models…".into(),
        })?;
        check_cancel(cancel)?;
        current()?;
        let entry = moonkit_llm::ProviderEntry {
            models: self.provider.manual.clone(),
            ..Default::default()
        };
        let models =
            match discover_models(&access.endpoint, &self.provider.kind, &entry, cancel).await {
                Ok(models) => models,
                Err(SetupError::Discovery(
                    error @ (ProviderError::NoModels
                    | ProviderError::Request(
                        ModelError::ModelNotFound | ModelError::Http { status: 405 },
                    )),
                )) => {
                    let fallback = model_candidates(&self.provider.kind, &entry, vec![]);
                    if fallback.is_empty() {
                        return Err(error.into());
                    }
                    emit(Event::Progress {
                        message: "No live model catalog. Suggested and manual IDs remain untested."
                            .into(),
                    })?;
                    fallback
                },
                Err(SetupError::Discovery(error)) => return Err(error.into()),
                Err(SetupError::Cancelled) => return Err(Error::Cancelled),
                Err(error) => return Err(error.into()),
            };
        self.update_models(models, access.key.as_ref().map(|k| k.expose_secret()))
    }

    async fn detect(
        &self,
        access: Access,
        single: Option<&str>,
        cancel: &CancellationToken,
        emit: &impl Fn(Event) -> Result<()>,
        permit: &mut Permit,
    ) -> Result<Vec<ProbeOutcome>> {
        let p = &self.provider;
        let targets: Vec<_> = p
            .models
            .iter()
            .filter(|m| single.map_or(m.enabled, |id| id == m.id))
            .map(|m| {
                Ok(ProbeTarget {
                    instance: p.id.clone(),
                    model: m.id.clone(),
                    provider: permit.observe(super::tuning::provider(
                        &access.endpoint,
                        &p.kind,
                        m,
                    )?),
                })
            })
            .collect::<Result<_>>()?;
        if targets.is_empty() {
            return Err(Error::Missing);
        }
        emit(Event::Progress {
            message: "Testing model access…".into(),
        })?;
        let mut recorded = Ok(());
        let results = ProbeRunner::default()
            .run(targets, cancel, |progress| {
                if permit.retry_at.is_some() {
                    return;
                }
                if recorded.is_ok() {
                    recorded = permit.record(progress.outcome.status);
                }
                let message = match permit.retry_at {
                    Some(until) => format!(
                        "Provider rate limit reached after {} of {} checks. Try again in {} seconds.",
                        progress.completed, progress.total,
                        until.saturating_sub(super::limits::now_ms()).div_ceil(1000)
                    ),
                    None => format!("Checked {} of {} models", progress.completed, progress.total),
                };
                if emit(Event::Progress { message }).is_err() {
                    cancel.cancel();
                }
            })
            .await;
        check_cancel(cancel)?;
        permit.check()?;
        recorded?;
        Ok(results?)
    }
}
