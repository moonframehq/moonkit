use {
    crate::{Claim, Missed, Phase, Timing, Trigger, UnixMillis},
    serde::{Deserialize, Serialize},
};

/// A job as a store keeps it. `P` is what the app does when it runs, which
/// this crate never looks at.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Job<P> {
    pub id: String,
    pub trigger: Trigger,
    pub missed: Missed,
    pub timing: Timing,
    pub payload: P,
}

impl<P> Job<P> {
    /// A job waiting for its first occurrence after `now`, which runs once
    /// for any it misses.
    pub fn new(id: impl Into<String>, trigger: Trigger, payload: P, now: UnixMillis) -> Self {
        Self {
            id: id.into(),
            timing: Timing::armed(&trigger, now),
            missed: Missed::Latest,
            trigger,
            payload,
        }
    }

    /// See [`Timing::claim`].
    pub fn claim(&mut self, now: UnixMillis) -> Claim {
        self.timing.claim(&self.trigger, self.missed, now)
    }

    /// See [`Timing::finish`].
    pub fn finish(&mut self, phase: Phase, now: UnixMillis) {
        self.timing.finish(&self.trigger, phase, now);
    }
}

/// A run that ended. `D` is what the app keeps of it: how it went, its
/// output, its cost.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Run<D> {
    pub job_id: String,
    pub started_at: UnixMillis,
    pub finished_at: UnixMillis,
    pub detail: D,
}
