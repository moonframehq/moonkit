//! Route grants are direct edges between opaque choices in one profile.
//! Never look up a replacement by alias, model name, or provider default.
use std::collections::HashSet;

use {
    crate::protocol::{MAX_FALLBACKS, Model},
    uuid::Uuid,
};

use super::{
    error::{Error, Result},
    settings::Settings,
};

struct Destinations<'a>(HashSet<&'a str>);

impl<'a> Destinations<'a> {
    fn new(settings: &'a Settings) -> Result<Self> {
        let mut all = HashSet::new();
        let mut providers = HashSet::new();
        let mut eligible = HashSet::new();
        for account in &settings.accounts {
            let p = &account.provider;
            if !providers.insert(&p.id) || Uuid::parse_str(&p.id).is_err() {
                return Err(Error::Route);
            }
            let mut ids = HashSet::new();
            for m in &p.models {
                if !all.insert(&m.choice)
                    || !ids.insert(&m.id)
                    || Uuid::parse_str(&m.choice).is_err()
                {
                    return Err(Error::Route);
                }
                // A free discovery can yield untested models. Don't
                // force a paid probe to opt in to an explicit destination.
                if account.local.is_none()
                    && p.enabled
                    && p.ready
                    && m.enabled
                    && matches!(m.status.as_str(), "untested" | "supported")
                {
                    eligible.insert(m.choice.as_str());
                }
            }
        }
        Ok(Self(eligible))
    }

    fn check(&self, primary: &str, fallbacks: &[String]) -> Result<()> {
        if fallbacks.is_empty() {
            return Ok(());
        }
        if fallbacks.len() > MAX_FALLBACKS || !self.0.contains(primary) {
            return Err(Error::Route);
        }
        for (index, choice) in fallbacks.iter().enumerate() {
            if choice == primary
                || !self.0.contains(choice.as_str())
                || fallbacks[..index].contains(choice)
            {
                return Err(Error::Route);
            }
        }
        Ok(())
    }
}

impl Settings {
    fn routes(&self) -> impl Iterator<Item = &Model> {
        self.accounts
            .iter()
            .flat_map(|a| &a.provider.models)
            .filter(|m| !m.tuning.fallbacks.is_empty())
    }

    /// Check the proposed list before applying any other tuning. In
    /// particular, changing the wire API resets a prior probe verdict.
    pub(super) fn validate_route(&self, primary: &str, fallbacks: &[String]) -> Result<()> {
        if fallbacks.is_empty() {
            return Ok(());
        }
        Destinations::new(self)?.check(primary, fallbacks)
    }

    /// Reject ambiguous or invalid saved routes before any credential access.
    pub(super) fn validate_routes(&self) -> Result<()> {
        if self.routes().next().is_none() {
            return Ok(());
        }
        let destinations = Destinations::new(self)?;
        for m in self.routes() {
            destinations.check(&m.choice, &m.tuning.fallbacks)?;
        }
        Ok(())
    }

    /// A settings edit or probe revoked a destination. Clear the entire
    /// affected list so no later choice is silently promoted in its place.
    pub(super) fn clear_stale_routes(&mut self) -> Result<()> {
        if self.routes().next().is_none() {
            return Ok(());
        }
        let destinations = Destinations::new(self)?;
        let stale: HashSet<_> = self
            .routes()
            .filter(|m| destinations.check(&m.choice, &m.tuning.fallbacks).is_err())
            .map(|m| m.choice.clone())
            .collect();
        for m in self
            .accounts
            .iter_mut()
            .flat_map(|a| &mut a.provider.models)
        {
            if stale.contains(&m.choice) {
                m.tuning.fallbacks.clear();
            }
        }
        Ok(())
    }
}
