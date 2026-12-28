use {
    crate::{Error, Result},
    std::fmt,
};

/// Longer answers are refused before they are parsed.
const MAX_ANSWER: usize = 1024 * 1024;

type Parse<T> = Box<dyn FnOnce(&str) -> Result<T> + Send>;

/// A script to run in a page, and how to read what it answers.
///
/// The script is one expression whose value is a string. [`Call::read`] takes
/// that string itself, not the JSON an engine may wrap a script's value in.
/// It is `Send`, so an async driver can hold one while the page answers.
pub struct Call<T> {
    script: String,
    parse: Parse<T>,
}

impl<T> Call<T> {
    pub(crate) fn new(
        script: String,
        parse: impl FnOnce(&str) -> Result<T> + Send + 'static,
    ) -> Self {
        Self {
            script,
            parse: Box::new(parse),
        }
    }

    #[must_use]
    pub fn script(&self) -> &str {
        &self.script
    }

    /// Reads what the script answered.
    ///
    /// # Errors
    ///
    /// When the answer is too long or not one this script gives, which a page
    /// that shares a world with the script can bring about.
    pub fn read(self, answer: &str) -> Result<T> {
        if answer.len() > MAX_ANSWER {
            return Err(Error::TooLong(answer.len()));
        }
        (self.parse)(answer)
    }
}

impl<T> fmt::Debug for Call<T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Call").finish_non_exhaustive()
    }
}
