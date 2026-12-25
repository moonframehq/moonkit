use {
    crate::{Days, Error, Result, TimeOfDay, UnixMillis, Zone, calendar},
    serde::{Deserialize, Serialize},
    std::{iter, num::NonZeroU64},
};

/// What makes a job run.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", tag = "kind")]
#[non_exhaustive]
pub enum Trigger {
    /// Only when someone starts it.
    Manual,
    /// Once.
    At { at: UnixMillis },
    /// At a fixed interval, counted from `anchor` when it has one.
    Every {
        every_ms: NonZeroU64,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        anchor: Option<UnixMillis>,
    },
    /// At a time of day on some days, in a zone.
    Calendar {
        time: TimeOfDay,
        days: Days,
        zone: Zone,
    },
    /// See [`CronExpr`](crate::CronExpr) for how this differs from Unix cron.
    #[cfg(feature = "cron")]
    Cron { expr: crate::CronExpr, zone: Zone },
}

impl Trigger {
    pub fn every_ms(every_ms: u64) -> Result<Self> {
        Ok(Self::Every {
            every_ms: NonZeroU64::new(every_ms).ok_or(Error::Interval)?,
            anchor: None,
        })
    }

    pub fn every_secs(seconds: u64) -> Result<Self> {
        Self::every_ms(seconds.saturating_mul(1000))
    }

    /// The first occurrence strictly after `after`, or `None` when there is
    /// no other.
    ///
    /// `phase` is where an interval without an anchor of its own counts from,
    /// `after` when `None`. Other triggers ignore it.
    pub fn next_after(&self, after: UnixMillis, phase: Option<UnixMillis>) -> Option<UnixMillis> {
        match self {
            Self::Manual => None,
            Self::At { at } => Some(*at).filter(|at| *at > after),
            Self::Every { every_ms, anchor } => {
                next_interval(*every_ms, anchor.or(phase).unwrap_or(after), after)
            },
            Self::Calendar { time, days, zone } => calendar::next(*time, *days, *zone, after),
            #[cfg(feature = "cron")]
            Self::Cron { expr, zone } => expr.next(*zone, after),
        }
    }

    /// Every occurrence after `after`, for a preview. An interval, and most
    /// calendars, never end: `take` what you need.
    pub fn upcoming(&self, after: UnixMillis) -> impl Iterator<Item = UnixMillis> {
        iter::successors(self.next_after(after, None), move |last| {
            self.next_after(*last, Some(after))
        })
    }
}

fn next_interval(
    every_ms: NonZeroU64,
    anchor: UnixMillis,
    after: UnixMillis,
) -> Option<UnixMillis> {
    if anchor > after {
        return Some(anchor);
    }
    let step = i64::try_from(every_ms.get()).ok()?;
    let passed = after.0.checked_sub(anchor.0)? / step;
    let elapsed = passed.checked_add(1)?.checked_mul(step)?;
    anchor.0.checked_add(elapsed).map(UnixMillis)
}
