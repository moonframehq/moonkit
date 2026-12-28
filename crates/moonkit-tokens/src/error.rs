pub type Result<T, E = Error> = std::result::Result<T, E>;

/// Text that names nothing this crate knows.
#[derive(Debug, PartialEq, Eq, thiserror::Error)]
#[non_exhaustive]
pub enum Error {
    #[error("unknown range '{0}', expected 24h, 7d, 30d or 90d")]
    Range(String),
}
