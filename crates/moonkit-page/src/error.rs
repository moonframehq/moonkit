pub type Result<T, E = Error> = std::result::Result<T, E>;

/// Why a page gave no answer that can be used.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum Error {
    #[error("the page's answer could not be read")]
    Answer(#[from] serde_json::Error),
    #[error("the page's answer is {0} bytes, too long to read")]
    TooLong(usize),
    /// The page closed, or went to another address, before it answered.
    #[error("the page is gone")]
    Gone,
    /// What was asked of it may still have been done.
    #[error("the page did not answer in time")]
    TimedOut,
    #[error("this web engine cannot do that")]
    Unsupported,
    #[error("the web engine failed")]
    Engine(#[source] Box<dyn std::error::Error + Send + Sync>),
    #[error("not a place on a page")]
    NotOnPage,
    #[error("'{0}' does not name an element, expected one such as s1e2")]
    ElementId(String),
}
