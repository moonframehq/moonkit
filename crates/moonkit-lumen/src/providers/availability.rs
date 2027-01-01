//! Private evidence for the existing Model.status and Model.reason fields.
//! Only an acknowledged probe result can establish or disprove access.
use {crate::protocol::ModelStatus, std::collections::HashMap};

use {
    moonkit_provider_setup::{ProbeOutcome, ProbeStatus},
    serde::{Deserialize, Serialize},
};

use super::{
    error::{Error, Result},
    settings::Settings,
};

#[derive(Default, Serialize, Deserialize)]
pub(super) struct Availability {
    // Only probes have committed since this revision. Any other settings
    // write, including one from an older helper, ends that interval.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    base_revision: Option<u64>,
    #[serde(default, skip_serializing_if = "HashMap::is_empty")]
    evidence: HashMap<String, Evidence>,
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum Evidence {
    UnsupportedSince(u64),
    LimitedUntil(u64),
}

pub(super) struct Batch {
    pub revision: u64,
    pub instance: String,
    pub outcomes: Vec<ProbeOutcome>,
    pub retry_at: Option<u64>,
}

impl Availability {
    pub(super) fn is_empty(&self) -> bool {
        self.base_revision.is_none() && self.evidence.is_empty()
    }

    pub(super) fn configuration_changed(&mut self) {
        self.base_revision = None;
    }
}

impl Settings {
    /// Only for an already authorized batch holding its instance lock.
    /// A new request must always pass the exact revision check first.
    pub(super) fn check_probe(&self, revision: u64) -> Result<()> {
        if self
            .availability
            .base_revision
            .is_some_and(|base| base <= revision && revision <= self.revision)
        {
            return Ok(());
        }
        self.check(revision)
    }

    /// Older v1 helpers kept deadlines only in the instance backoff file.
    /// Recover those lazily, without opening any credentials. A broken
    /// backoff file must not prevent the user from editing or signing out.
    pub(super) fn restore_legacy_limits(&mut self, host: &super::store::Host) {
        if !self.availability.is_empty() {
            return;
        }
        for account in self.accounts.iter().filter(|a| a.local.is_none()) {
            let mut limited = account
                .provider
                .models
                .iter()
                .filter(|m| m.status == ModelStatus::Limited)
                .peekable();
            if limited.peek().is_none() {
                continue;
            }
            let Ok(until) = super::limits::Permit::deadline(host, account) else {
                continue;
            };
            for model in limited {
                self.availability
                    .evidence
                    .insert(model.choice.clone(), Evidence::LimitedUntil(until));
            }
        }
    }

    /// An expired limit is no evidence of access. Do not restore old
    /// fallbacks or auxiliary pins, and never trigger a paid recheck here.
    pub(super) fn expire_limits(&mut self, now: u64) {
        if self.availability.evidence.is_empty() {
            return;
        }
        let mut previous = std::mem::take(&mut self.availability.evidence);
        for model in self
            .accounts
            .iter_mut()
            .flat_map(|a| &mut a.provider.models)
        {
            let Some(evidence) = previous.remove(&model.choice) else {
                continue;
            };
            match (&evidence, model.status) {
                (Evidence::LimitedUntil(deadline), ModelStatus::Limited) if *deadline <= now => {
                    model.status = ModelStatus::Untested;
                    model.reason = None;
                },
                (Evidence::LimitedUntil(_), ModelStatus::Limited)
                | (Evidence::UnsupportedSince(_), ModelStatus::Unsupported) => {
                    self.availability
                        .evidence
                        .insert(model.choice.clone(), evidence);
                },
                _ => {},
            }
        }
    }

    /// Merge only the verdicts into the latest settings. In particular,
    /// don't restore routes invalidated by another instance's failed check.
    pub(super) fn apply_probes(&mut self, batch: Batch, now: u64) -> Result<()> {
        self.check_probe(batch.revision)?;
        self.availability
            .base_revision
            .get_or_insert(batch.revision);
        let account = self
            .accounts
            .iter_mut()
            .find(|a| a.provider.id == batch.instance && a.local.is_none())
            .ok_or(Error::Stale)?;
        if !account.provider.enabled || !account.provider.ready {
            return Err(Error::Stale);
        }
        let mut models = account
            .provider
            .models
            .iter_mut()
            .map(|m| (m.id.clone(), m))
            .collect::<HashMap<_, _>>();
        for outcome in batch.outcomes {
            if outcome.instance != batch.instance {
                return Err(Error::Stale);
            }
            let model = models.remove(&outcome.model).ok_or(Error::Stale)?;
            let prior_denial = model.status == ModelStatus::Unsupported;
            let evidence = &mut self.availability.evidence;
            match outcome.status {
                ProbeStatus::Supported => {
                    model.status = ModelStatus::Supported;
                    model.reason = None;
                    evidence.remove(&model.choice);
                },
                ProbeStatus::Unsupported { reason } => {
                    let detail = reason.to_string();
                    if !prior_denial || model.reason.as_ref() != Some(&detail) {
                        evidence.insert(model.choice.clone(), Evidence::UnsupportedSince(now));
                    }
                    model.status = ModelStatus::Unsupported;
                    model.reason = Some(detail);
                },
                ProbeStatus::Unavailable { reason } => {
                    if !prior_denial {
                        model.status = ModelStatus::Unavailable;
                        model.reason = Some(reason.to_string());
                    }
                },
                ProbeStatus::Limited => {
                    if !prior_denial {
                        model.status = ModelStatus::Limited;
                        model.reason =
                            Some("Provider rate limit reached. Retry after the cooldown.".into());
                        evidence.insert(
                            model.choice.clone(),
                            Evidence::LimitedUntil(batch.retry_at.ok_or(Error::Invalid)?),
                        );
                    }
                    // Detection is serial for a single instance. The runner
                    // reports remaining queued targets as limited as well,
                    // but no request was sent for any of them.
                    break;
                },
            }
        }
        self.clear_stale_routes()?;
        self.ensure_default();
        Ok(())
    }
}
