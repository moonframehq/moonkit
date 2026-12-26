use {
    crate::{Error, Result, UnixMillis, Zone, time::utc},
    cron::Schedule,
    serde::{Deserialize, Serialize},
    std::{fmt, str::FromStr, sync::Arc},
};

/// A cron expression in the `cron` crate's dialect, which Moltis's saved jobs
/// use. It takes five fields (`minute hour day month weekday`), six (seconds
/// first), seven (a year last), or a shorthand such as `@daily`.
///
/// It is **not** Unix cron in two ways:
///
/// - Weekday numbers count from 1 for **Sunday**, so `0 9 * * 1` is Sunday,
///   and 0 is refused. Names such as `MON-FRI` mean the same in both.
/// - With both a day of the month and a weekday, both must match. Unix cron
///   takes either.
///
/// A time skipped by a clock change does not run that day, and a repeated one
/// runs twice.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(into = "String", try_from = "String")]
pub struct CronExpr {
    text: String,
    schedule: Arc<Schedule>,
}

impl CronExpr {
    pub fn as_str(&self) -> &str {
        &self.text
    }

    pub(crate) fn next(&self, zone: Zone, after: UnixMillis) -> Option<UnixMillis> {
        let after = utc(after)?.with_timezone(&zone.0);
        let next = self.schedule.after(&after).next()?;
        Some(UnixMillis(next.timestamp_millis()))
    }
}

impl FromStr for CronExpr {
    type Err = Error;

    fn from_str(text: &str) -> Result<Self> {
        // The crate wants seconds first; five fields gain them, and any year.
        let schedule = text
            .parse::<Schedule>()
            .or_else(|_| format!("0 {text} *").parse::<Schedule>())
            .map_err(|source| Error::Cron {
                expr: text.to_owned(),
                source: Box::new(source),
            })?;
        Ok(Self {
            text: text.to_owned(),
            schedule: Arc::new(schedule),
        })
    }
}

impl PartialEq for CronExpr {
    fn eq(&self, other: &Self) -> bool {
        self.text == other.text
    }
}

impl Eq for CronExpr {}

impl TryFrom<String> for CronExpr {
    type Error = Error;

    fn try_from(text: String) -> Result<Self> {
        text.parse()
    }
}

impl From<CronExpr> for String {
    fn from(expr: CronExpr) -> Self {
        expr.text
    }
}

impl fmt::Display for CronExpr {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.text)
    }
}
