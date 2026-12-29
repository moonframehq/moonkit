use {
    crate::{Error, Result},
    std::time::Duration,
};

/// Retry state for one WAL transition. Copy the initial value for each open.
/// The budget starts before the first probe and spans both probes and writes.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Retry {
    timeout: Duration,
    next: Duration,
    maximum: Duration,
}

impl Retry {
    /// Wait the same positive interval after each retryable result.
    /// A zero timeout allows just the initial attempt.
    pub fn fixed(timeout: Duration, delay: Duration) -> Result<Self> {
        Self::exponential(timeout, delay, delay)
    }

    /// Double the positive initial delay up to the inclusive maximum.
    pub fn exponential(timeout: Duration, initial: Duration, maximum: Duration) -> Result<Self> {
        if initial.is_zero() {
            return Err(Error::ZeroDelay);
        }
        if initial > maximum {
            return Err(Error::InvalidCap { initial, maximum });
        }
        Ok(Self {
            timeout,
            next: initial,
            maximum,
        })
    }

    /// Given total elapsed time, return the wait before another attempt.
    /// Shorten the last wait to the remaining budget. Like the stores, check
    /// the budget after a failed attempt, so SQLite's own busy handler and
    /// the final attempt can outlast it.
    ///
    /// ```
    /// use {moonkit_sqlite::Retry, std::time::Duration};
    /// let mut retry = Retry::fixed(Duration::from_secs(5), Duration::from_millis(10))?;
    /// assert_eq!(retry.next_delay(Duration::ZERO), Some(Duration::from_millis(10)));
    /// assert_eq!(retry.next_delay(Duration::from_secs(5)), None);
    /// # Ok::<(), moonkit_sqlite::Error>(())
    /// ```
    #[must_use]
    pub fn next_delay(&mut self, elapsed: Duration) -> Option<Duration> {
        if elapsed >= self.timeout {
            return None;
        }
        let delay = self.next.min(self.timeout - elapsed);
        self.next = self.next.saturating_mul(2).min(self.maximum);
        Some(delay)
    }
}
