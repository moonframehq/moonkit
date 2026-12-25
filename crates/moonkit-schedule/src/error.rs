pub type Result<T, E = Error> = std::result::Result<T, E>;

/// A trigger that cannot be built. Once built, one always computes.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum Error {
    #[cfg(feature = "cron")]
    #[error("invalid cron expression '{expr}'")]
    Cron {
        expr: String,
        /// The parser's own error, boxed so its crate stays out of this API.
        source: Box<dyn std::error::Error + Send + Sync>,
    },
    #[error("an interval must be longer than zero")]
    Interval,
    #[error("a calendar trigger needs at least one day")]
    NoDays,
    #[error("invalid time of day '{0}', expected HH:MM")]
    TimeOfDay(String),
    #[error("unknown time zone '{0}'")]
    Zone(String),
}
