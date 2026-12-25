//! A time of day on some days of the week.

use {
    crate::{Error, UnixMillis, Zone},
    chrono::{Datelike, LocalResult, NaiveDateTime, NaiveTime, TimeDelta, TimeZone},
    serde::{Deserialize, Serialize},
    std::{fmt, str::FromStr},
};

/// A time of day, to the minute.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(into = "String", try_from = "String")]
pub struct TimeOfDay(NaiveTime);

impl TimeOfDay {
    pub fn new(hour: u32, minute: u32) -> Option<Self> {
        NaiveTime::from_hms_opt(hour, minute, 0).map(Self)
    }
}

impl FromStr for TimeOfDay {
    type Err = Error;

    /// `HH:MM`, in 24-hour form.
    fn from_str(text: &str) -> Result<Self, Error> {
        let digits = |part: &str| {
            let two = part.len() == 2 && part.bytes().all(|b| b.is_ascii_digit());
            two.then(|| part.parse().ok()).flatten()
        };
        text.split_once(':')
            .and_then(|(hour, minute)| Self::new(digits(hour)?, digits(minute)?))
            .ok_or_else(|| Error::TimeOfDay(text.to_owned()))
    }
}

impl TryFrom<String> for TimeOfDay {
    type Error = Error;

    fn try_from(text: String) -> Result<Self, Error> {
        text.parse()
    }
}

impl From<TimeOfDay> for String {
    fn from(time: TimeOfDay) -> Self {
        time.to_string()
    }
}

impl fmt::Display for TimeOfDay {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.0.format("%H:%M"))
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Day {
    Mon,
    Tue,
    Wed,
    Thu,
    Fri,
    Sat,
    Sun,
}

impl Day {
    pub const ALL: [Self; 7] = [
        Self::Mon,
        Self::Tue,
        Self::Wed,
        Self::Thu,
        Self::Fri,
        Self::Sat,
        Self::Sun,
    ];
}

/// Days of the week, never none. Serialized as a list: `["mon", "fri"]`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(into = "Vec<Day>", try_from = "Vec<Day>")]
pub struct Days(u8);

impl Days {
    pub const DAILY: Self = Self(0b111_1111);
    pub const WEEKDAYS: Self = Self(0b001_1111);
    pub const WEEKENDS: Self = Self(0b110_0000);

    pub fn new(days: impl IntoIterator<Item = Day>) -> Result<Self, Error> {
        let set = days.into_iter().fold(0, |set, day| set | 1 << day as u8);
        if set == 0 {
            return Err(Error::NoDays);
        }
        Ok(Self(set))
    }

    pub fn contains(self, day: Day) -> bool {
        self.0 & (1 << day as u8) != 0
    }

    pub fn iter(self) -> impl Iterator<Item = Day> {
        Day::ALL.into_iter().filter(move |day| self.contains(*day))
    }

    fn has(self, weekday: chrono::Weekday) -> bool {
        self.0 & (1 << weekday.num_days_from_monday()) != 0
    }
}

impl TryFrom<Vec<Day>> for Days {
    type Error = Error;

    fn try_from(days: Vec<Day>) -> Result<Self, Error> {
        Self::new(days)
    }
}

impl From<Days> for Vec<Day> {
    fn from(days: Days) -> Self {
        days.iter().collect()
    }
}

const MINUTES_PER_DAY: i64 = 1440;

/// The first occurrence strictly after `after`.
///
/// Each chosen day has one occurrence. A time the clocks skip in spring moves
/// to the first minute that exists; one they repeat in autumn is its first.
pub(crate) fn next(
    time: TimeOfDay,
    days: Days,
    zone: Zone,
    after: UnixMillis,
) -> Option<UnixMillis> {
    let today = after.utc()?.with_timezone(&zone.0).date_naive();
    // A week finds any day; the second covers one whose time has just passed
    // or that a zone left out when it crossed the date line.
    (0..=14).find_map(|offset| {
        let date = today.checked_add_signed(TimeDelta::days(offset))?;
        if !days.has(date.weekday()) {
            return None;
        }
        first_valid(date.and_time(time.0), zone).filter(|at| *at > after)
    })
}

fn first_valid(local: NaiveDateTime, zone: Zone) -> Option<UnixMillis> {
    (0..=MINUTES_PER_DAY).find_map(|minute| {
        let local = local.checked_add_signed(TimeDelta::minutes(minute))?;
        match zone.0.from_local_datetime(&local) {
            LocalResult::None => None,
            LocalResult::Single(at) | LocalResult::Ambiguous(at, _) => {
                Some(UnixMillis(at.timestamp_millis()))
            },
        }
    })
}
