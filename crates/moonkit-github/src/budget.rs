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

impl Limit {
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
pub(crate) struct Limits(Vec<(Account, Limit)>);

impl Limits {
    pub(crate) fn len(&self) -> usize {
        self.0.len()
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
        if limit.until().0.saturating_sub(now.0) > 86_400_000
            || matches!(limit, Limit::Primary(_, q) if q.remaining > q.limit || q.limit == 0)
        {
            return Err(Error::Invalid("quota"));
        }
        self.0.retain(|(_, previous)| previous.until() > now);
        if let Some((_, previous)) = self
            .0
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
            }
            return Ok(());
        }
        if self.0.len() >= 512 {
            return Err(Error::Capacity);
        }
        self.0.push((account.clone(), limit));
        Ok(())
    }

    pub(crate) fn budget(&self, account: &Account, resource: Resource, now: UnixMillis) -> Budget {
        let mut current = Budget::default();
        for (a, limit) in &self.0 {
            if a != account || limit.until() <= now {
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
        self.0.retain(|(a, _)| a != account);
    }
}
