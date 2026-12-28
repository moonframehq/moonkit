use {
    crate::{Error, Result, UnixMillis},
    serde::{Deserialize, Serialize},
    std::str::FromStr,
};

const HOUR: i64 = 3_600_000;
const DAY: i64 = 24 * HOUR;

/// How far back a summary goes, ending now.
#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
pub enum Range {
    #[serde(rename = "24h")]
    Day,
    #[serde(rename = "7d")]
    Week,
    #[default]
    #[serde(rename = "30d")]
    Month,
    #[serde(rename = "90d")]
    Quarter,
}

impl Range {
    pub const ALL: [Self; 4] = [Self::Day, Self::Week, Self::Month, Self::Quarter];

    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Day => "24h",
            Self::Week => "7d",
            Self::Month => "30d",
            Self::Quarter => "90d",
        }
    }

    /// How many points its series has.
    #[must_use]
    pub fn points(self) -> i64 {
        match self {
            Self::Day => 24,
            Self::Week => 7,
            Self::Month => 30,
            Self::Quarter => 90,
        }
    }

    #[must_use]
    pub fn bucket(self) -> Bucket {
        match self {
            Self::Day => Bucket::Hour,
            Self::Week | Self::Month | Self::Quarter => Bucket::Day,
        }
    }
}

impl FromStr for Range {
    type Err = Error;

    fn from_str(text: &str) -> Result<Self> {
        Self::ALL
            .into_iter()
            .find(|range| range.as_str() == text)
            .ok_or_else(|| Error::Range(text.to_owned()))
    }
}

/// How long one point of the series is.
#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Bucket {
    Hour,
    #[default]
    Day,
}

impl Bucket {
    #[must_use]
    pub fn millis(self) -> i64 {
        match self {
            Self::Hour => HOUR,
            Self::Day => DAY,
        }
    }
}

/// The times a summary covers, `since` and `until` included.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Span {
    range: Range,
    since: UnixMillis,
    until: UnixMillis,
    utc_offset_ms: i64,
}

impl Span {
    /// `range` up to `now`: whole hours or whole local days, the current one
    /// included. `utc_offset_ms` is the viewer's offset from UTC, east
    /// positive, so days start at their midnight. One offset serves the whole
    /// span: days before a clock change start an hour off.
    #[must_use]
    pub fn ending(range: Range, now: UnixMillis, utc_offset_ms: i64) -> Self {
        let start = start_of(now, range.bucket(), utc_offset_ms);
        Self {
            range,
            since: UnixMillis(
                start
                    .0
                    .saturating_sub((range.points() - 1) * range.bucket().millis()),
            ),
            until: now,
            utc_offset_ms,
        }
    }

    /// The same span just before this one, ending as far into its last point
    /// as this one does, so the two cover equal lengths.
    #[must_use]
    pub fn previous(&self) -> Self {
        let length = self.range.points() * self.range.bucket().millis();
        Self {
            since: UnixMillis(self.since.0.saturating_sub(length)),
            until: UnixMillis(
                self.until
                    .0
                    .saturating_sub(length)
                    .min(self.since.0.saturating_sub(1)),
            ),
            ..*self
        }
    }

    /// The start of the point `at` falls in, whether or not the span covers it.
    #[must_use]
    pub fn bucket_of(&self, at: UnixMillis) -> UnixMillis {
        start_of(at, self.range.bucket(), self.utc_offset_ms)
    }

    #[must_use]
    pub fn range(&self) -> Range {
        self.range
    }

    #[must_use]
    pub fn since(&self) -> UnixMillis {
        self.since
    }

    #[must_use]
    pub fn until(&self) -> UnixMillis {
        self.until
    }
}

/// Stops at the first and last times there are, since a time read from a
/// damaged log can be any number.
fn start_of(at: UnixMillis, bucket: Bucket, utc_offset_ms: i64) -> UnixMillis {
    let step = bucket.millis();
    let local = at.0.saturating_add(utc_offset_ms);
    let start = local.div_euclid(step).saturating_mul(step);
    UnixMillis(start.saturating_sub(utc_offset_ms))
}
