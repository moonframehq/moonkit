use {
    crate::Transcript,
    moonkit_time::UnixMillis,
    std::{num::NonZeroU32, ops::RangeInclusive, time::Duration},
};

/// How fast a [`Replay`] goes through the time between two messages.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Pace {
    /// How many seconds pass in one of playing.
    pub speed: NonZeroU32,
    /// The least time between two messages, so that each can be seen. It
    /// counts over `most`.
    pub least: Duration,
    /// The most time without one: quiet hours longer than this are folded.
    /// `None` plays them in full.
    pub most: Option<Duration>,
}

impl Default for Pace {
    /// An hour in half a minute, with a message at least every 0.4 and at most
    /// every 1.2 seconds.
    fn default() -> Self {
        Self {
            speed: NonZeroU32::new(120).unwrap_or(NonZeroU32::MIN),
            least: Duration::from_millis(400),
            most: Some(Duration::from_millis(1200)),
        }
    }
}

/// Turns time spent playing into the time that is shown, and back.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Replay {
    /// Where each stretch begins, in playing time and in the time shown, and
    /// the end of the last. Both only go up. Never empty.
    stops: Vec<(Duration, UnixMillis)>,
}

impl Replay {
    /// Plays the messages of `transcript` within `span`.
    pub fn new(transcript: &Transcript, span: RangeInclusive<UnixMillis>, pace: Pace) -> Self {
        let (from, to) = (*span.start(), *span.end());
        let mut stops = vec![(Duration::ZERO, from)];
        let mut played = Duration::ZERO;
        let times = transcript.messages.iter().map(|message| message.at);
        let within = times.filter(|at| (from..=to).contains(at));
        for at in within.chain([to.max(from)]) {
            let before = stops.last().map_or(from, |(_, before)| *before);
            played = played.saturating_add(pace.time(before, at));
            stops.push((played, at));
        }
        Self { stops }
    }

    /// How long it plays.
    pub fn length(&self) -> Duration {
        self.stops.last().map_or(Duration::ZERO, |(end, _)| *end)
    }

    /// The time shown after playing for `played`.
    pub fn time_at(&self, played: Duration) -> UnixMillis {
        let next = self.stops.partition_point(|(start, _)| *start <= played);
        let Some(&(start, from)) = self.stops.get(next.saturating_sub(1)) else {
            return UnixMillis(0);
        };
        let Some(&(end, to)) = self.stops.get(next) else {
            return from;
        };
        let part = part(played.as_secs_f64(), start.as_secs_f64(), end.as_secs_f64());
        let passed = to.0.abs_diff(from.0) as f64 * part;
        UnixMillis(from.0.saturating_add_unsigned(passed as u64)).min(to)
    }

    /// How long it has played when it shows `at`.
    pub fn played_at(&self, at: UnixMillis) -> Duration {
        let next = self.stops.partition_point(|(_, time)| *time <= at);
        let Some(&(start, from)) = self.stops.get(next.saturating_sub(1)) else {
            return Duration::ZERO;
        };
        let Some(&(end, to)) = self.stops.get(next) else {
            return self.length();
        };
        let part = part(at.0 as f64, from.0 as f64, to.0 as f64);
        let passed = Duration::try_from_secs_f64((end - start).as_secs_f64() * part);
        start.saturating_add(passed.unwrap_or(end - start)).min(end)
    }
}

impl Pace {
    fn time(self, from: UnixMillis, to: UnixMillis) -> Duration {
        let passed = u64::try_from(to.0.saturating_sub(from.0)).unwrap_or(0);
        let time = Duration::from_millis(passed) / self.speed.get();
        time.min(self.most.unwrap_or(Duration::MAX)).max(self.least)
    }
}

/// How far `at` is from `start` to `end`, from 0 to 1.
fn part(at: f64, start: f64, end: f64) -> f64 {
    if end <= start {
        return 0.;
    }
    ((at - start) / (end - start)).clamp(0., 1.)
}
