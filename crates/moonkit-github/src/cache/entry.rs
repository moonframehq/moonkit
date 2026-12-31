//! Order summaries by upstream revision, then request start. Details can
//! arrive independently, but can only be combined within the same revision.
use {
    super::{Claim, Invalidation, Origin, RETAIN_MS},
    crate::{Checks, Field, Key, Report, Sample, Snapshot, State, UnixMillis},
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

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(super) struct Entry {
    pub(super) key: Key,
    pub(super) snapshot: Option<Arc<Snapshot>>,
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
            bytes: 0,
            claim: None,
            invalidated: None,
            received: None,
            at_cutoff: Details::default(),
        }
    }

    pub(super) fn validate(&self, snapshot: &Snapshot) -> crate::Result<()> {
        let observed = snapshot.summary.observed;
        // Old files stored only request start. A report could spend at
        // most the retention interval in transit before being accepted.
        let received = self
            .received
            .unwrap_or_else(|| UnixMillis(observed.0.saturating_add(RETAIN_MS - 1)));
        if received.0.saturating_sub(observed.0) >= RETAIN_MS {
            return Err(crate::Error::Invalid("receipt time"));
        }
        snapshot.validate(received)
    }

    pub(super) fn available(&self, now: UnixMillis) -> Option<&Snapshot> {
        self.snapshot.as_deref().filter(|snapshot| {
            let age = now.0.saturating_sub(snapshot.summary.observed.0);
            (0..RETAIN_MS).contains(&age)
        })
    }

    pub(super) fn active(&self, now: UnixMillis) -> Option<&Claim> {
        self.claim.as_ref().filter(|claim| claim.expires > now)
    }

    pub(super) fn invalidate(&mut self, now: UnixMillis) {
        let cutoff = self.invalidated.map_or(now, |mark| mark.cutoff().max(now));
        self.invalidated = Some(Invalidation::Pending(cutoff));
        self.at_cutoff = Details::default();
        if let Some(claim) = &mut self.claim {
            claim.superseded = true;
        }
    }

    pub(super) fn fresh(&self, fields: &[Field], since: UnixMillis, now: UnixMillis) -> bool {
        let Some(snapshot) = self.available(now) else {
            return false;
        };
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
        report: Report,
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
        let mut replace_summary = true;
        if let Some(old) = self.snapshot.as_deref() {
            let current = &old.summary.value;
            if current.updated_at > report.summary.updated_at
                || (current.state == State::Merged && report.summary.state != State::Merged)
            {
                return None;
            }
            replace_summary = report.summary.updated_at > current.updated_at
                || (report.summary.state == State::Merged && current.state != State::Merged)
                || at > old.summary.observed
                || (at == old.summary.observed
                    && matches!(self.invalidated, Some(Invalidation::Pending(_))));
        }
        let previous = self
            .available(now)
            .filter(|old| old.summary.value.same_revision(&report.summary));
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
