//! Active time of a recorded run. It stands still only while the run has
//! nothing to do but wait for an approval.
use std::{
    future::poll_fn,
    sync::{Mutex, PoisonError},
    task::{Poll, Waker},
    time::{Duration, Instant},
};

use crate::Host;

pub(super) struct Clock<'a> {
    host: &'a dyn Host,
    state: Mutex<State>,
}

struct State {
    active: Duration,
    paused: Duration,
    /// Both of the above are exact at this moment.
    at: Instant,
    /// Calls that started and neither settled nor wait for an approval.
    working: usize,
    waiting: usize,
    deadline: Option<Waker>,
}

impl State {
    fn is_paused(&self) -> bool {
        self.waiting > 0 && self.working == 0
    }

    fn advance(&mut self, now: Instant) {
        let passed = now.saturating_duration_since(self.at);
        self.at = now;
        let total = if self.is_paused() {
            &mut self.paused
        } else {
            &mut self.active
        };
        *total = total.saturating_add(passed);
    }
}

impl<'a> Clock<'a> {
    pub fn new(host: &'a dyn Host, active: Duration) -> Self {
        Self {
            host,
            state: Mutex::new(State {
                active,
                paused: Duration::ZERO,
                at: host.now(),
                working: 0,
                waiting: 0,
                deadline: None,
            }),
        }
    }

    /// Count the time up to now under the old state, then change it.
    fn update<T>(&self, change: impl FnOnce(&mut State) -> T) -> T {
        let now = self.host.now();
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        state.advance(now);
        let value = change(&mut state);
        let waker = if state.is_paused() {
            None
        } else {
            state.deadline.take()
        };
        drop(state);
        if let Some(waker) = waker {
            waker.wake();
        }
        value
    }

    pub fn active(&self) -> Duration {
        self.update(|state| state.active)
    }

    /// Hold this from the moment a call starts until it settles.
    pub fn work(&self) -> Work<'_> {
        self.update(|state| state.working += 1);
        Work(self)
    }

    async fn running(&self) {
        poll_fn(|context| {
            let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
            if !state.is_paused() {
                return Poll::Ready(());
            }
            // The end of the pause wakes it. No timer runs meanwhile.
            state.deadline = Some(context.waker().clone());
            Poll::Pending
        })
        .await;
    }

    /// Resolve once the run has been active for `timeout` in total.
    pub async fn spent(&self, timeout: Duration) {
        loop {
            self.running().await;
            let (active, paused) = self.update(|state| (state.active, state.paused));
            let left = timeout.saturating_sub(active);
            if left.is_zero() {
                return;
            }
            self.host.sleep(left).await;
            self.running().await;
            // A timer that no pause overlapped has measured active time.
            if self.update(|state| state.paused) == paused {
                return;
            }
        }
    }
}

pub(super) struct Work<'a>(&'a Clock<'a>);

impl Work<'_> {
    /// Await a person's or a policy's answer.
    pub async fn wait<T>(&self, answer: impl Future<Output = T>) -> T {
        self.0.update(|state| {
            state.working -= 1;
            state.waiting += 1;
        });
        let _waiting = Waiting(self.0);
        answer.await
    }
}

impl Drop for Work<'_> {
    fn drop(&mut self) {
        self.0.update(|state| state.working -= 1);
    }
}

struct Waiting<'a>(&'a Clock<'a>);

impl Drop for Waiting<'_> {
    fn drop(&mut self) {
        self.0.update(|state| {
            state.waiting -= 1;
            state.working += 1;
        });
    }
}

/// Without a clock an approval counts like any other time.
pub(super) async fn wait<T>(work: Option<&Work<'_>>, answer: impl Future<Output = T>) -> T {
    match work {
        Some(work) => work.wait(answer).await,
        None => answer.await,
    }
}
