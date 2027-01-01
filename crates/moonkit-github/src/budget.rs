//! A reported quota is already the whole account's. Never add peer counters.

use {
    crate::{Account, Error, Result, UnixMillis},
    serde::{Deserialize, Serialize},
};

/// Separate primary budgets. A secondary pause can cover both.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Resource {
    GraphQl,
    Rest,
}

/// GitHub's latest allowance for one reset window.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Quota {
    pub limit: u64,
    pub remaining: u64,
    pub reset: UnixMillis,
}

/// A pause can also come from Retry-After without any usage counters.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Limit {
    Primary(Resource, Quota),
    Retry(Resource, UnixMillis),
    Secondary(UnixMillis),
}

const MAX_LIMITS: usize = 512;
const MAX_WINDOW_MS: i64 = 86_400_000;

impl Limit {
    fn validate(self, recorded: Option<UnixMillis>) -> Result<()> {
        if matches!(self, Self::Primary(_, q) if q.limit == 0 || q.remaining > q.limit)
            || recorded.is_some_and(|at| self.until().0.saturating_sub(at.0) > MAX_WINDOW_MS)
        {
            return Err(Error::Invalid("quota"));
        }
        Ok(())
    }

    fn blocking(self) -> bool {
        !matches!(self, Self::Primary(_, q) if q.remaining > 0)
    }

    fn until(self) -> UnixMillis {
        match self {
            Self::Primary(_, quota) => quota.reset,
            Self::Retry(_, until) | Self::Secondary(until) => until,
        }
    }

    fn same_bucket(self, other: Self) -> bool {
        match self {
            Self::Primary(resource, quota) => {
                matches!(other, Self::Primary(r, q) if r == resource && q.reset == quota.reset)
            },
            Self::Retry(resource, _) => matches!(other, Self::Retry(r, _) if r == resource),
            Self::Secondary(_) => matches!(other, Self::Secondary(_)),
        }
    }
}

/// The tightest active counter and the longest relevant pause.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Budget {
    pub quota: Option<Quota>,
    pub paused_until: Option<UnixMillis>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Limits {
    limits: Vec<(Account, Limit)>,
    // Version 1 originally didn't persist a reference time. Check legacy
    // deadlines against the caller's clock when reading the budget.
    #[serde(default)]
    limits_at: Option<UnixMillis>,
}

impl Limits {
    pub(crate) fn validate(&self) -> Result<()> {
        if self.limits.len() > MAX_LIMITS {
            return Err(Error::Capacity);
        }
        for (_, limit) in &self.limits {
            limit.validate(self.limits_at)?;
        }
        Ok(())
    }

    pub(crate) fn record(
        &mut self,
        account: &Account,
        limit: Limit,
        now: UnixMillis,
    ) -> Result<()> {
        if limit.until() <= now {
            return Ok(());
        }
        limit.validate(Some(now))?;
        let reference = self.limits_at.map_or(now, |at| at.max(now));
        self.limits
            .retain(|(_, old)| old.until() > now && old.validate(Some(reference)).is_ok());
        if let Some((_, previous)) = self
            .limits
            .iter_mut()
            .find(|(a, old)| a == account && old.same_bucket(limit))
        {
            let replace = match limit {
                Limit::Primary(_, q) => {
                    matches!(previous, Limit::Primary(_, old) if q.remaining < old.remaining)
                },
                Limit::Retry(..) | Limit::Secondary(_) => limit.until() > previous.until(),
            };
            if replace {
                *previous = limit;
                self.limits_at = Some(reference);
            }
            return Ok(());
        }
        if self.limits.len() >= MAX_LIMITS {
            if !limit.blocking() {
                return Err(Error::Capacity);
            }
            // Never displace a pause. Prefer discarding a counter that
            // would expire soonest, regardless of its account.
            let index = self
                .limits
                .iter()
                .enumerate()
                .filter(|(_, (_, old))| !old.blocking())
                .min_by_key(|(_, (_, old))| old.until())
                .map(|(i, _)| i)
                .ok_or(Error::Capacity)?;
            self.limits.swap_remove(index);
        }
        self.limits_at = Some(reference);
        self.limits.push((account.clone(), limit));
        Ok(())
    }

    pub(crate) fn budget(&self, account: &Account, resource: Resource, now: UnixMillis) -> Budget {
        let mut current = Budget::default();
        let reference = self.limits_at.unwrap_or(now);
        for (a, limit) in &self.limits {
            if a != account || limit.until() <= now || limit.validate(Some(reference)).is_err() {
                continue;
            }
            match *limit {
                Limit::Primary(r, q) => {
                    if r != resource {
                        continue;
                    }
                    if current.quota.is_none_or(|old| q.remaining < old.remaining) {
                        current.quota = Some(q);
                    }
                    if q.remaining > 0 {
                        continue;
                    }
                },
                Limit::Retry(r, _) if r != resource => continue,
                Limit::Retry(..) | Limit::Secondary(_) => {},
            }
            current.paused_until = current.paused_until.max(Some(limit.until()));
        }
        current
    }

    pub(crate) fn forget(&mut self, account: &Account) {
        self.limits.retain(|(a, _)| a != account);
    }
}
