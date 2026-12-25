//! Where a job stands: armed, running, paused or over.

use {
    crate::{Trigger, UnixMillis},
    serde::{Deserialize, Serialize},
};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum State {
    #[default]
    Active,
    Paused,
    /// Its trigger has no occurrence left.
    Done,
    /// It passed [`Timing::expires_at`].
    Expired,
}

/// What to do about occurrences missed while the app or computer slept. They
/// always count as one, so a job never catches up run by run.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", tag = "kind")]
pub enum Missed {
    /// Run once, however late.
    Latest,
    /// Wait for the next one when `after_ms` late or more.
    Skip { after_ms: u64 },
}

/// Where an interval without an anchor counts its next run from.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Phase {
    /// From when the run was due: runs keep a steady beat.
    Scheduled,
    /// From when the run ended: a full interval passes between runs.
    Finished,
}

/// The run going on now.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Running {
    pub since: UnixMillis,
    /// The occurrence it stands for, or `None` when someone started it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scheduled_at: Option<UnixMillis>,
}

/// What [`Timing::claim`] decided.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[must_use]
pub enum Claim {
    /// Nothing changed: not due, not active, or already running.
    Idle,
    /// The job is now running. Do the work, then call [`Timing::finish`].
    Run { scheduled_at: UnixMillis },
    /// Too late to run, and armed for its next occurrence if it has one.
    Skipped { scheduled_at: UnixMillis },
    /// It is over.
    Expired,
}

/// A job's place in its schedule. Plain data: save it with the job after any
/// call that changes it, before starting the work it claims.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Timing {
    pub state: State,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next_at: Option<UnixMillis>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub running: Option<Running>,
    /// The last instant it may run.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expires_at: Option<UnixMillis>,
}

impl Timing {
    /// A new job's, waiting for its first occurrence after `now`.
    pub fn armed(trigger: &Trigger, now: UnixMillis) -> Self {
        let mut timing = Self::default();
        timing.arm(trigger, now);
        timing
    }

    /// Makes it active and waits for the first occurrence after `now`: to
    /// resume it, or after its trigger was edited. A run going on continues.
    pub fn arm(&mut self, trigger: &Trigger, now: UnixMillis) {
        self.state = State::Active;
        self.schedule(trigger, trigger.next_after(now, None));
    }

    /// Stops it from running until [`Self::arm`]. A run going on continues.
    pub fn pause(&mut self) {
        self.state = State::Paused;
        self.next_at = None;
    }

    /// When to call [`Self::claim`] next.
    pub fn wake_at(&self) -> Option<UnixMillis> {
        if self.state != State::Active || self.running.is_some() {
            return None;
        }
        [self.next_at, self.expires_at].into_iter().flatten().min()
    }

    /// Takes the occurrence due at `now`, if there is one.
    pub fn claim(&mut self, trigger: &Trigger, missed: Missed, now: UnixMillis) -> Claim {
        if self.wake_at().is_none_or(|at| at > now) {
            return Claim::Idle;
        }
        // The last instant still counts, for an occurrence falling on it.
        let over = |end| end < now || (end == now && self.next_at != Some(end));
        if self.expires_at.is_some_and(over) {
            self.state = State::Expired;
            self.next_at = None;
            return Claim::Expired;
        }
        let Some(scheduled_at) = self.next_at else {
            return Claim::Idle;
        };
        let late = now.0.abs_diff(scheduled_at.0);
        if matches!(missed, Missed::Skip { after_ms } if late >= after_ms) {
            self.schedule(trigger, trigger.next_after(now, Some(scheduled_at)));
            return Claim::Skipped { scheduled_at };
        }
        self.running = Some(Running {
            since: now,
            scheduled_at: Some(scheduled_at),
        });
        Claim::Run { scheduled_at }
    }

    /// Starts a run by hand, whatever the state. `false` when one is going on.
    #[must_use]
    pub fn start(&mut self, now: UnixMillis) -> bool {
        if self.running.is_some() {
            return false;
        }
        self.running = Some(Running {
            since: now,
            scheduled_at: None,
        });
        true
    }

    /// Ends the run going on and waits for the next occurrence after `now`.
    /// A run started by hand leaves a [`Phase::Scheduled`] beat as it was.
    pub fn finish(&mut self, trigger: &Trigger, phase: Phase, now: UnixMillis) {
        let Some(running) = self.running.take() else {
            return;
        };
        if self.state != State::Active {
            return;
        }
        let next = match (phase, running.scheduled_at) {
            (Phase::Scheduled, None) => return,
            (Phase::Scheduled, due) => trigger.next_after(now, due),
            (Phase::Finished, _) => trigger.next_after(now, None),
        };
        self.schedule(trigger, next);
    }

    /// Drops a run started more than `limit_ms` ago, such as one a crash cut
    /// short. Its occurrence is still due, so the next claim runs it again.
    #[must_use]
    pub fn release_stuck(&mut self, limit_ms: u64, now: UnixMillis) -> bool {
        let stuck = |run: Running| now > run.since && now.0.abs_diff(run.since.0) > limit_ms;
        if !self.running.is_some_and(stuck) {
            return false;
        }
        self.running = None;
        true
    }

    fn schedule(&mut self, trigger: &Trigger, next: Option<UnixMillis>) {
        self.next_at = next;
        if next.is_none() && *trigger != Trigger::Manual {
            self.state = State::Done;
        }
    }
}
