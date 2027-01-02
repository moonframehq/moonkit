//! Destination failures and explicit Retry-After are independent. A circuit
//! probe may bypass the former. It must never bypass a server's minimum wait.
use {
    moonkit_llm::{Error, LlmProvider, ProviderIdentity},
    std::{
        sync::{Arc, Mutex},
        time::{Duration, Instant},
    },
};

/// Share only within one profile and credential revision. The third
/// consecutive failure opens a destination for sixty seconds. A server's
/// Retry-After also applies across turns, even after a single rejection.
#[derive(Default, Clone)]
pub struct CircuitBreakers(Arc<Mutex<Vec<Failure>>>);

#[derive(Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub(super) struct Destination {
    pub identity: ProviderIdentity,
    pub scope: Option<String>,
}

impl Destination {
    pub(super) fn new(provider: &dyn LlmProvider) -> Self {
        Self {
            identity: crate::chain::identity(provider),
            scope: provider.history_scope(),
        }
    }
}

struct Failure {
    destination: Destination,
    count: u32,
    last: Instant,
    hint: Option<Hint>,
}

// Subtract elapsed time instead of adding an untrusted duration to Instant.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) struct Hint {
    start: Instant,
    delay: Duration,
}

impl Hint {
    fn remaining(self, now: Instant) -> Duration {
        self.delay
            .saturating_sub(now.saturating_duration_since(self.start))
    }
}

/// A destination's failures without the process-local clock.
#[derive(Clone, serde::Serialize, serde::Deserialize)]
pub(super) struct Cooldown {
    pub slot: usize,
    failures: u32,
    since_last: Duration,
    retry_after: Option<Duration>,
}

impl Cooldown {
    pub fn elapse(&mut self, time: Duration) {
        self.since_last = self.since_last.saturating_add(time);
        self.retry_after = self.retry_after.map(|wait| wait.saturating_sub(time));
    }
}

pub(super) enum Availability {
    Ready,
    Tripped,
    Cooling(Duration),
}

impl CircuitBreakers {
    fn states(&self, now: Instant) -> std::sync::MutexGuard<'_, Vec<Failure>> {
        let mut states = self
            .0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        states.retain_mut(|state| {
            if now.saturating_duration_since(state.last) >= Duration::from_secs(60) {
                state.count = 0;
            }
            state.hint = state.hint.filter(|hint| !hint.remaining(now).is_zero());
            state.count > 0 || state.hint.is_some()
        });
        states
    }

    pub(super) fn save(&self, slot: usize, dest: &Destination, now: Instant) -> Option<Cooldown> {
        let states = self.states(now);
        let state = states.iter().find(|s| s.destination == *dest)?;
        Some(Cooldown {
            slot,
            failures: state.count,
            since_last: now.saturating_duration_since(state.last),
            retry_after: state.hint.map(|hint| hint.remaining(now)),
        })
    }

    /// Anything already known here is newer than what was saved.
    pub(super) fn restore(&self, dest: Destination, now: Instant, saved: &Cooldown) {
        let mut states = self.states(now);
        if states.iter().any(|s| s.destination == dest) {
            return;
        }
        // An Instant cannot always go back that far. Forget old failures
        // then, as a live breaker does after a minute.
        let last = now.checked_sub(saved.since_last);
        states.push(Failure {
            destination: dest,
            count: last.map_or(0, |_| saved.failures),
            last: last.unwrap_or(now),
            hint: saved.retry_after.map(|delay| Hint { start: now, delay }),
        });
    }

    pub(super) fn availability(&self, dest: &Destination, now: Instant) -> Availability {
        let states = self.states(now);
        let Some(state) = states.iter().find(|s| s.destination == *dest) else {
            return Availability::Ready;
        };
        if let Some(hint) = state.hint {
            return Availability::Cooling(hint.remaining(now));
        }
        if state.count >= 3 {
            return Availability::Tripped;
        }
        Availability::Ready
    }

    pub(super) fn check_hint(&self, dest: &Destination, now: Instant) -> moonkit_llm::Result<()> {
        if let Availability::Cooling(delay) = self.availability(dest, now) {
            return Err(Error::RateLimited {
                retry_after: Some(delay),
            });
        }
        Ok(())
    }

    pub(super) fn success(&self, dest: &Destination, now: Instant) {
        if let Some(state) = self.states(now).iter_mut().find(|s| s.destination == *dest) {
            // A concurrent request may already have extended the cooldown.
            state.count = 0;
        }
    }

    pub(super) fn failure(&self, dest: &Destination, now: Instant, error: &Error) -> Option<Hint> {
        let mut states = self.states(now);
        let state = if let Some(index) = states.iter().position(|s| s.destination == *dest) {
            &mut states[index]
        } else {
            let index = states.len();
            states.push(Failure {
                destination: dest.clone(),
                count: 0,
                last: now,
                hint: None,
            });
            &mut states[index]
        };
        state.count = state.count.saturating_add(1);
        state.last = now;
        let Error::RateLimited {
            retry_after: Some(delay),
        } = error
        else {
            return None;
        };
        let hint = Hint {
            start: now,
            delay: *delay,
        };
        if state
            .hint
            .is_some_and(|prior| prior.remaining(now) >= *delay)
        {
            return None;
        }
        state.hint = Some(hint);
        Some(hint)
    }

    // A host timer can use a virtual clock. Clear only the exact wait that
    // completed, and only after sleep (a cancelled timer clears nothing).
    pub(super) fn waited(&self, dest: &Destination, now: Instant, hint: Hint) {
        if let Some(state) = self
            .states(now)
            .iter_mut()
            .find(|s| s.destination == *dest && s.hint == Some(hint))
        {
            state.hint = None;
        }
    }
}
