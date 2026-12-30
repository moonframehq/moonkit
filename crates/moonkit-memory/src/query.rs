//! What someone typed, as SQLite FTS5 expressions.

/// The most words one search looks for.
const MOST: usize = 32;

/// The words of a search. FTS5's own syntax is never taken from the text:
/// each word is quoted, and matches as the start of one.
///
/// Punctuation separates words, as FTS5's `unicode61` tokenizer does, so
/// `cargo-nextest` is found. An underscore stays: FTS5 reads `"a_b"` as `a`
/// followed by `b`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Query {
    /// Never empty.
    pub(crate) words: Vec<String>,
}

impl Query {
    /// `None` when `text` holds no word.
    #[must_use]
    pub fn new(text: &str) -> Option<Self> {
        let words: Vec<String> = words(text).take(MOST).map(str::to_owned).collect();
        (!words.is_empty()).then_some(Self { words })
    }

    /// Matches what holds every word.
    ///
    /// The words have only space between them, which FTS5 reads as `AND` but
    /// for one thing: it passes over a word its tokenizer leaves out, such as
    /// 🅰, where after `AND` that word would match nothing.
    #[must_use]
    pub fn every(&self) -> String {
        self.join(" ")
    }

    /// Matches what holds any of the words.
    #[must_use]
    pub fn any(&self) -> String {
        self.join(" OR ")
    }

    /// The expressions to search with in turn, until one finds something:
    /// every word, then any of them. A single word has only one.
    pub fn tries(&self) -> impl Iterator<Item = String> + use<> {
        let any = (self.words.len() > 1).then(|| self.any());
        std::iter::once(self.every()).chain(any)
    }

    fn join(&self, operator: &str) -> String {
        let terms: Vec<String> = self
            .words
            .iter()
            .map(|word| format!("\"{word}\"*"))
            .collect();
        terms.join(operator)
    }
}

/// The words of `text`. Accents written as marks of their own are part of
/// theirs, as they are to FTS5.
pub(crate) fn words(text: &str) -> impl Iterator<Item = &str> {
    text.split(|c: char| !c.is_alphanumeric() && c != '_' && !matches!(c, '\u{300}'..='\u{36f}'))
        .filter(|word| word.contains(char::is_alphanumeric))
}
