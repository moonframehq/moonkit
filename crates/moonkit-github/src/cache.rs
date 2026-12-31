//! Decisions shared by blocking, async and in-process callers.
mod entry;
use entry::Entry;
#[cfg(feature = "sqlite")]
pub(crate) mod sqlite;

use {
    crate::{
        Account, Budget, Error, Field, Key, Limit, Report, Resource, Result, Scope, Snapshot,
        UnixMillis, budget::Limits,
    },
    serde::{Deserialize, Serialize},
    std::sync::Arc,
};

const MAX_PULLS: usize = 512;
const RETAIN_MS: i64 = 24 * 60 * 60 * 1000;
const LEASE_MS: i64 = 30_000;
pub(crate) const MAX_BYTES: usize = 32 * 1024 * 1024;
// Leave room for the 512 bounded keys, leases and quota records even when
// all their strings need escaping. A full cache must still accept a pause.
const SNAPSHOT_BYTES: usize = MAX_BYTES - 4 * 1024 * 1024;

/// A single worker's right to finish one request on the issuing store.
/// Keep this with the coordinator. Workers return a [`Report`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Lease {
    key: Key,
    claim: Claim,
}

impl Lease {
    pub fn key(&self) -> &Key {
        &self.key
    }

    pub fn expires(&self) -> UnixMillis {
        self.claim.expires
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
struct Claim {
    // Independent stores and rolled-back transactions can issue the same
    // generation. A random identifier binds a lease to its exact claim.
    #[serde(default)]
    id: [u8; 16],
    generation: u64,
    expires: UnixMillis,
    superseded: bool,
}

impl Claim {
    fn matches(&self, lease: &Lease) -> bool {
        self.generation == lease.claim.generation && self.id == lease.claim.id
    }
}

/// Only the holder of `Fetch` should ask GitHub. Other readers can display
/// the cached snapshot while they wait.
#[derive(Clone, Debug, PartialEq, Eq)]
#[must_use]
pub enum Refresh {
    Fresh,
    /// Wait for a rate limit or a future observation cutoff, then retry.
    Paused(UnixMillis),
    InFlight(UnixMillis),
    Fetch(Lease),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
enum Invalidation {
    Pending(UnixMillis),
    Refreshed(UnixMillis),
}

impl Invalidation {
    fn cutoff(self) -> UnixMillis {
        match self {
            Self::Pending(at) | Self::Refreshed(at) => at,
        }
    }
}

/// One bounded cache. Use [`Self::encode`] and [`Self::decode`] to persist
/// it from an app's own store. Network calls belong outside transactions.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Cache {
    generation: u64,
    entries: Vec<Entry>,
    limits: Limits,
}

#[derive(Serialize, Deserialize)]
struct Saved<E, L> {
    version: u32,
    generation: u64,
    entries: E,
    #[serde(flatten)]
    limits: L,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Origin {
    Claimed,
    Shared,
}

impl Cache {
    /// Versioned local format. Never send the entire cache to a peer.
    pub fn encode(&self) -> Result<Vec<u8>> {
        let bytes = serde_json::to_vec(&Saved {
            version: 1,
            generation: self.generation,
            entries: &self.entries,
            limits: &self.limits,
        })?;
        if bytes.len() > MAX_BYTES {
            return Err(Error::Capacity);
        }
        Ok(bytes)
    }

    pub fn decode(bytes: &[u8]) -> Result<Self> {
        if bytes.len() > MAX_BYTES {
            return Err(Error::Capacity);
        }
        let saved: Saved<Vec<Entry>, Limits> = serde_json::from_slice(bytes)?;
        if saved.version != 1 {
            return Err(Error::Version(saved.version));
        }
        let mut cache = Self {
            generation: saved.generation,
            entries: saved.entries,
            limits: saved.limits,
        };
        cache.validate()?;
        Ok(cache)
    }

    fn validate(&mut self) -> Result<()> {
        self.limits.validate()?;
        if self.entries.len() > MAX_PULLS {
            return Err(Error::Capacity);
        }
        let mut keys = std::collections::HashSet::new();
        let mut remaining = SNAPSHOT_BYTES;
        for entry in &mut self.entries {
            if !keys.insert(&entry.key)
                || entry
                    .claim
                    .as_ref()
                    .is_some_and(|claim| claim.generation > self.generation)
            {
                return Err(Error::Invalid("cache entry"));
            }
            if let Some(snapshot) = &entry.snapshot {
                entry.validate(snapshot)?;
                entry.bytes = serde_json::to_vec(snapshot)?.len();
                remaining = remaining.checked_sub(entry.bytes).ok_or(Error::Capacity)?;
            }
        }
        Ok(())
    }

    /// Show the last successful read even during a pause or a refresh.
    pub fn get(&self, key: &Key, now: UnixMillis) -> Option<&Snapshot> {
        self.entries.iter().find(|e| &e.key == key)?.available(now)
    }

    pub fn budget(&self, account: &Account, resource: Resource, now: UnixMillis) -> Budget {
        self.limits.budget(account, resource, now)
    }

    /// Record an observation independently of whether a PR read succeeded.
    pub fn record_limit(&mut self, account: &Account, limit: Limit, now: UnixMillis) -> Result<()> {
        self.limits.record(account, limit, now)
    }

    fn entry(&mut self, key: &Key, now: UnixMillis) -> Result<&mut Entry> {
        if let Some(i) = self.entries.iter().position(|entry| &entry.key == key) {
            return Ok(&mut self.entries[i]);
        }
        if self.entries.len() == MAX_PULLS {
            let oldest = self
                .entries
                .iter()
                .enumerate()
                .filter(|(_, entry)| entry.active(now).is_none())
                .min_by_key(|(_, entry)| {
                    entry
                        .snapshot
                        .as_ref()
                        .map(|s| s.summary.observed)
                        .max(entry.invalidated.map(Invalidation::cutoff))
                })
                .map(|(i, _)| i)
                .ok_or(Error::Capacity)?;
            self.entries.swap_remove(oldest);
        }
        let i = self.entries.len();
        self.entries.push(Entry::new(key.clone()));
        Ok(&mut self.entries[i])
    }

    /// Claim an upstream read if the requested fields are due. Supply the
    /// oldest acceptable observation time, based on the app's refresh policy.
    pub fn begin(
        &mut self,
        key: &Key,
        resource: Resource,
        fields: &[Field],
        since: UnixMillis,
        now: UnixMillis,
    ) -> Result<Refresh> {
        if let Some(answer) = self.ready(key, resource, fields, since, now) {
            return Ok(answer);
        }
        self.claim(key, now)
    }

    pub(crate) fn ready(
        &self,
        key: &Key,
        resource: Resource,
        fields: &[Field],
        since: UnixMillis,
        now: UnixMillis,
    ) -> Option<Refresh> {
        if let Some(entry) = self.entries.iter().find(|e| &e.key == key) {
            if entry.fresh(fields, since, now) {
                return Some(Refresh::Fresh);
            }
            if let Some(claim) = entry.active(now) {
                return Some(Refresh::InFlight(claim.expires));
            }
        }
        self.budget(key.scope.account(), resource, now)
            .paused_until
            .max((since > now).then_some(since))
            .map(Refresh::Paused)
    }

    pub(crate) fn shared_since(&self, key: &Key, since: UnixMillis) -> Result<UnixMillis> {
        let Some(mark) = self
            .entries
            .iter()
            .find(|e| &e.key == key)
            .and_then(|e| e.invalidated)
        else {
            return Ok(since);
        };
        let after = mark
            .cutoff()
            .0
            .checked_add(1)
            .ok_or(Error::Invalid("time"))?;
        Ok(since.max(UnixMillis(after)))
    }

    pub(crate) fn claim(&mut self, key: &Key, now: UnixMillis) -> Result<Refresh> {
        let mut id = [0; 16];
        getrandom::fill(&mut id)?;
        let claim = Claim {
            id,
            superseded: false,
            generation: self.generation.checked_add(1).ok_or(Error::Capacity)?,
            expires: UnixMillis(now.0.checked_add(LEASE_MS).ok_or(Error::Invalid("time"))?),
        };
        let entry = self.entry(key, now)?;
        entry.claim = Some(claim.clone());
        self.generation = claim.generation;
        Ok(Refresh::Fetch(Lease {
            key: key.clone(),
            claim,
        }))
    }

    /// Release a failed or cancelled read. A superseded lease has no effect.
    pub fn release(&mut self, lease: &Lease) {
        if let Some(entry) = self
            .entries
            .iter_mut()
            .find(|e| e.key == lease.key && e.claim.as_ref().is_some_and(|c| c.matches(lease)))
        {
            entry.claim = None;
        }
    }

    /// A push or webhook makes the current answer stale, including any
    /// outstanding read that began before the change.
    /// Keep the cutoff even before the first local read. It shares the
    /// entry bound and eviction policy with snapshots. Returns
    /// [`Error::Capacity`] if every slot is held by an active reader.
    pub fn invalidate(&mut self, key: &Key, now: UnixMillis) -> Result<()> {
        self.entry(key, now)?.invalidate(now);
        Ok(())
    }

    /// Complete a claim. Returns false for an expired or superseded worker.
    pub fn finish(&mut self, lease: &Lease, report: Report, now: UnixMillis) -> Result<bool> {
        if lease.key != report.key {
            return Err(Error::Invalid("claim target"));
        }
        let Some(claim) = self
            .entries
            .iter()
            .find(|entry| entry.key == lease.key)
            .and_then(|entry| entry.active(now))
            .filter(|claim| claim.matches(lease))
        else {
            return Ok(false);
        };
        let stale =
            claim.superseded || report.observed.0 < claim.expires.0.saturating_sub(LEASE_MS);
        self.release(lease);
        if stale {
            return Ok(false);
        }
        self.apply(report, now, Origin::Claimed)
    }

    /// Import one authorized peer or batch result. The caller must verify
    /// origin, grant and membership first. A replay cannot renew freshness.
    pub fn observe(&mut self, report: Report, now: UnixMillis) -> Result<bool> {
        self.apply(report, now, Origin::Shared)
    }

    fn apply(&mut self, report: Report, now: UnixMillis, origin: Origin) -> Result<bool> {
        report.validate(now)?;
        if now.0.saturating_sub(report.observed.0) >= RETAIN_MS {
            return Ok(false);
        }
        let entry = self.entry(&report.key, now)?;
        let Some(snapshot) = entry.merge(report, now, origin) else {
            return Ok(false);
        };
        entry.bytes = serde_json::to_vec(&snapshot)?.len();
        entry.snapshot = Some(Arc::clone(&snapshot));

        // A burst of large descriptions can reach the byte limit before
        // the count limit. Drop data, never the in-flight claim for it.
        let mut used = self.entries.iter().map(|entry| entry.bytes).sum::<usize>();
        while used > SNAPSHOT_BYTES {
            // Empty slots can still hold claims or webhook cutoffs. Only
            // rank actual snapshots, excluding the one we just installed.
            let (_, oldest) = self
                .entries
                .iter_mut()
                .filter_map(|entry| {
                    let candidate = entry.snapshot.as_ref()?;
                    if Arc::ptr_eq(candidate, &snapshot) {
                        return None;
                    }
                    Some((candidate.summary.observed, entry))
                })
                .min_by_key(|(observed, _)| *observed)
                .ok_or(Error::Capacity)?;
            used -= oldest.bytes;
            oldest.snapshot = None;
            oldest.bytes = 0;
        }
        Ok(true)
    }

    /// Revoke a grant, fencing outstanding reads. Check grants again on import.
    pub fn forget_scope(&mut self, scope: &Scope) {
        self.entries.retain(|e| &e.key.scope != scope);
    }

    /// Remove all records and pauses for a signed-out account.
    pub fn forget_account(&mut self, account: &Account) {
        self.entries.retain(|e| e.key.scope.account() != account);
        self.limits.forget(account);
    }
}
