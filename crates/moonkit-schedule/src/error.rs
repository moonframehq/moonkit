/// A trigger that cannot be built. Once built, one always computes.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
#[non_exhaustive]
pub enum Error {
    #[error("invalid cron expression '{expr}': {reason}")]
    Cron { expr: String, reason: String },
    #[error("an interval must be longer than zero")]
    Interval,
    #[error("a calendar trigger needs at least one day")]
    NoDays,
    #[error("invalid time of day '{0}', expected HH:MM")]
    TimeOfDay(String),
    #[error("unknown time zone '{0}'")]
    Zone(String),
}
