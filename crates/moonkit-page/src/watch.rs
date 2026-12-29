use std::{
    num::NonZeroU32,
    sync::{
        Arc,
        atomic::{AtomicI64, AtomicU32, Ordering},
    },
    time::{Duration, SystemTime, UNIX_EPOCH},
};

/// What a [`Reader`](crate::Reader) and its calls know together: how the
/// page's clock stands, and whether an action's answer was lost.
#[derive(Clone, Debug, Default)]
pub(crate) struct Watch(Arc<Known>);

#[derive(Debug, Default)]
struct Known {
    /// How many milliseconds the page's clock is ahead of ours: the browser may
    /// run on another computer.
    ahead: AtomicI64,
    /// The newest snapshot an action was asked of and never heard from; none
    /// is 0. Actions on the ones before it are refused as stale.
    unheard: AtomicU32,
}

impl Watch {
    /// The page's clock said `now` when ours said `ours`.
    pub(crate) fn read(&self, now: i64, ours: i64) {
        let ahead = now.saturating_sub(ours);
        self.0.ahead.store(ahead, Ordering::Relaxed);
    }

    /// The time `limit` after `ours`, by the page's clock.
    pub(crate) fn until(&self, limit: Duration, ours: i64) -> i64 {
        let limit = i64::try_from(limit.as_millis()).unwrap_or(i64::MAX);
        ours.saturating_add(self.0.ahead.load(Ordering::Relaxed))
            .saturating_add(limit)
    }

    /// Whether an action on `snapshot` may have been done unheard.
    pub(crate) fn unsure(&self, snapshot: NonZeroU32) -> bool {
        self.0.unheard.load(Ordering::Relaxed) == snapshot.get()
    }

    /// To hold while an action on `snapshot` is not answered.
    pub(crate) fn acting(&self, snapshot: NonZeroU32) -> Acting {
        Acting {
            watch: self.clone(),
            snapshot,
            heard: false,
        }
    }
}

/// An action no answer came to yet. Dropped so, it may have been done.
pub(crate) struct Acting {
    watch: Watch,
    snapshot: NonZeroU32,
    heard: bool,
}

impl Acting {
    pub(crate) fn heard(mut self) {
        self.heard = true;
    }
}

impl Drop for Acting {
    fn drop(&mut self) {
        if !self.heard {
            let snapshot = self.snapshot.get();
            self.watch.0.unheard.fetch_max(snapshot, Ordering::Relaxed);
        }
    }
}

/// Our clock, in milliseconds as the page's.
pub(crate) fn ours() -> i64 {
    let since = SystemTime::now().duration_since(UNIX_EPOCH);
    since.map_or(0, |since| {
        i64::try_from(since.as_millis()).unwrap_or(i64::MAX)
    })
}

#[cfg(test)]
mod tests;
