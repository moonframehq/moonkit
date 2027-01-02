//! Order summaries by upstream revision, then request start. Details can
//! arrive independently, but can only be combined within the same revision.
use {
    super::{Claim, Invalidation, LEASE_MS, Origin, RETAIN_MS},
    crate::{
        Checks, Error, Field, Key, Report, Result, Sample, Snapshot, State, UnixMillis,
        fleet::Requirement,
        model::{CLOCK_SKEW_MS, Update},
    },
    serde::{Deserialize, Serialize},
    std::sync::Arc,
};

/// At the exact webhook millisecond, only a new local claim can prove
/// ordering. Keep that proof separately for each group across restarts.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
struct Details {
    checks: bool,
    review: bool,
    description: bool,
}

impl Details {
    fn contains(self, field: Field) -> bool {
        match field {
            Field::Checks | Field::CompleteChecks => self.checks,
            Field::Review => self.review,
            Field::Description => self.description,
        }
    }
}

// Retain the ordering information even when the byte budget evicts all
// display data. The key and its claim can outlive that data.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
struct Stamp {
    observed: UnixMillis,
    updated_at: UnixMillis,
    state: State,
}

impl From<&Snapshot> for Stamp {
    fn from(snapshot: &Snapshot) -> Self {
        Self {
            observed: snapshot.summary.observed,
            updated_at: snapshot.summary.value.updated_at,
            state: snapshot.summary.value.state,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(super) struct Entry {
    pub(super) key: Key,
    pub(super) snapshot: Option<Arc<Snapshot>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    evicted: Option<Stamp>,
    #[serde(skip)]
    pub(super) bytes: usize,
    pub(super) claim: Option<Claim>,
    pub(super) invalidated: Option<Invalidation>,
    #[serde(default)]
    received: Option<UnixMillis>,
    #[serde(default)]
    at_cutoff: Details,
}

impl Entry {
    pub(super) fn new(key: Key) -> Self {
        Self {
            key,
            snapshot: None,
            evicted: None,
            bytes: 0,
            claim: None,
            invalidated: None,
            received: None,
            at_cutoff: Details::default(),
        }
    }

    pub(super) fn restore(&mut self, generation: u64) -> Result<()> {
        if let Some(claim) = &self.claim {
            claim.validate(generation)?;
        }
        if let Some(mark) = self.invalidated {
            super::expiry(mark.cutoff())?;
        }
        if let Some(stamp) = self.evicted {
            let received = self.received.ok_or(Error::Invalid("evicted snapshot"))?;
            if self.snapshot.is_some()
                || !(0..RETAIN_MS).contains(&received.0.saturating_sub(stamp.observed.0))
                || stamp.updated_at.0 > received.0.saturating_add(CLOCK_SKEW_MS)
            {
                return Err(Error::Invalid("evicted snapshot"));
            }
        }
        let Some(snapshot) = &mut self.snapshot else {
            return Ok(());
        };
        let observed = snapshot.summary.observed;
        // Old files stored only request start. A report could spend at
        // most the retention interval in transit before being accepted.
        let received = self
            .received
            .unwrap_or_else(|| UnixMillis(observed.0.saturating_add(RETAIN_MS - 1)));
        if received.0.saturating_sub(observed.0) >= RETAIN_MS {
            return Err(Error::Invalid("receipt time"));
        }
        snapshot.validate(received)?;
        if self.received.is_none() {
            // The original v1 writer carried details across changes of state
            // and update time, even within one millisecond. Only the summary
            // has a provable revision.
            let old = Arc::make_mut(snapshot);
            old.checks = None;
            old.review = None;
            old.description = None;
            self.received = Some(received);
            self.at_cutoff = Details::default();
        }
        self.bytes = super::snapshot_bytes(snapshot)?;
        Ok(())
    }

    pub(super) fn evict(&mut self) {
        self.evicted = self.snapshot.take().as_deref().map(Stamp::from);
        self.bytes = 0;
        self.at_cutoff = Details::default();
    }

    pub(super) fn observed(&self) -> Option<UnixMillis> {
        self.stamp().map(|stamp| stamp.observed)
    }

    fn stamp(&self) -> Option<Stamp> {
        self.snapshot.as_deref().map(Stamp::from).or(self.evicted)
    }

    pub(super) fn available(&self, now: UnixMillis) -> Option<&Snapshot> {
        self.snapshot.as_deref().filter(|snapshot| {
            let age = now.0.saturating_sub(snapshot.summary.observed.0);
            (0..RETAIN_MS).contains(&age)
        })
    }

    pub(super) fn check_clock(&self, now: UnixMillis) -> Result<()> {
        if self
            .invalidated
            .is_some_and(|mark| mark.cutoff().0 > now.0.saturating_add(CLOCK_SKEW_MS))
        {
            return Err(Error::Invalid("webhook cutoff"));
        }
        Ok(())
    }

    pub(super) fn active(&self, now: UnixMillis) -> Option<&Claim> {
        self.claim.as_ref().filter(|claim| {
            // Readers may sample time before acquiring the store lock. Only
            // allow skew for claims whose full lifetime was validated.
            claim.expires > now
                && match claim.issued {
                    Some(issued) => issued.0 <= now.0.saturating_add(CLOCK_SKEW_MS),
                    None => claim.expires.0.saturating_sub(now.0) <= LEASE_MS,
                }
        })
    }

    pub(super) fn invalidate(&mut self, now: UnixMillis) {
        let cutoff = self.invalidated.map_or(now, |mark| mark.cutoff().max(now));
        self.invalidated = Some(Invalidation::Pending(cutoff));
        self.at_cutoff = Details::default();
        if let Some(claim) = &mut self.claim {
            claim.superseded = true;
        }
    }

    pub(super) fn fresh(
        &self,
        fields: &[Field],
        since: UnixMillis,
        now: UnixMillis,
        requirement: &Requirement,
    ) -> bool {
        let Some(snapshot) = self.available(now) else {
            return false;
        };
        if !requirement.accepts(&snapshot.summary.value) {
            return false;
        }
        match self.invalidated {
            None => snapshot.covers(fields, since),
            Some(Invalidation::Pending(_)) => false,
            Some(Invalidation::Refreshed(at)) => {
                snapshot.summary.observed >= since.max(at)
                    && fields.iter().all(|&field| {
                        snapshot.observed(field).is_some_and(|time| {
                            time >= since
                                && (time > at || (time == at && self.at_cutoff.contains(field)))
                        })
                    })
            },
        }
    }

    pub(super) fn merge(
        &mut self,
        mut report: Report,
        now: UnixMillis,
        origin: Origin,
    ) -> Option<Arc<Snapshot>> {
        let cutoff = self.invalidated.map(Invalidation::cutoff);
        let at = report.observed;
        if cutoff.is_some_and(|t| at < t || (at == t && origin == Origin::Shared)) {
            return None;
        }

        // A newer upstream revision wins even if its request started
        // earlier. Expiry must never reopen a confirmed merge.
        let replace_summary = if let Some(current) = self.stamp() {
            match report
                .summary
                .update_against(current.updated_at, current.state)
            {
                Update::Reject => return None,
                Update::Replace => true,
                Update::Tied => {
                    at > current.observed
                        || (at == current.observed
                            && matches!(self.invalidated, Some(Invalidation::Pending(_))))
                },
            }
        } else {
            true
        };
        let previous = self
            .available(now)
            .filter(|old| old.summary.value.revision() == report.summary.revision());
        if !replace_summary && previous.is_none() {
            return None;
        }

        let boundary = Some(at) == cutoff;
        let mut proof = previous.map_or_else(Details::default, |_| self.at_cutoff);
        let checks = previous.and_then(|old| old.checks.as_ref());
        let take = Details {
            checks: report.checks.is_some()
                && (improves(checks, at, boundary && !proof.checks)
                    || (matches!(report.checks, Some(Checks::Complete(_)))
                        && checks.is_some_and(|old| {
                            old.observed == at && matches!(old.value, Checks::Partial(_))
                        }))),
            review: report.review.is_some()
                && improves(
                    previous.and_then(|s| s.review.as_ref()),
                    at,
                    boundary && !proof.review,
                ),
            description: report.description.is_some()
                && improves(
                    previous.and_then(|s| s.description.as_ref()),
                    at,
                    boundary && !proof.description,
                ),
        };
        if !replace_summary && take == Details::default() {
            return None;
        }

        // Clone only groups we retain, and only after excluding no-op replays.
        report.compact();
        let mut next = Snapshot::from(report);
        if let Some(old) = previous {
            if !replace_summary {
                next.summary = old.summary.clone();
            }
            if !take.checks {
                next.checks.clone_from(&old.checks);
            }
            if !take.review {
                next.review.clone_from(&old.review);
            }
            if !take.description {
                next.description.clone_from(&old.description);
            }
        }
        self.evicted = None;
        if replace_summary {
            self.received = Some(now);
        }
        if boundary {
            proof.checks |= take.checks;
            proof.review |= take.review;
            proof.description |= take.description;
        }
        self.at_cutoff = proof;
        self.invalidated = cutoff.map(Invalidation::Refreshed);
        Some(Arc::new(next))
    }
}

fn improves<T>(old: Option<&Sample<T>>, at: UnixMillis, stale_at_boundary: bool) -> bool {
    old.is_none_or(|s| s.observed < at || (s.observed == at && stale_at_boundary))
}
