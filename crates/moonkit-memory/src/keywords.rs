//! Which words of a prompt are worth looking notes up by, so a long one does
//! not find every note through a word such as "the".

use {
    crate::{Query, query::words},
    std::{cmp::Reverse, collections::HashSet},
    unicode_normalization::{UnicodeNormalization, char::is_combining_mark},
};

/// Words too common to say what a prompt is about.
const COMMON: &[&str] = &[
    "about", "after", "again", "all", "also", "and", "any", "are", "back", "been", "before", "but",
    "can", "could", "did", "does", "doing", "done", "for", "from", "get", "had", "has", "have",
    "here", "how", "into", "its", "just", "let", "like", "make", "more", "need", "not", "now",
    "our", "out", "please", "should", "some", "than", "that", "the", "their", "them", "then",
    "there", "these", "this", "use", "using", "want", "was", "were", "what", "when", "where",
    "which", "while", "who", "why", "will", "with", "would", "you", "your",
];

/// The most keywords one prompt gives.
const MOST: usize = 24;
/// The shortest keyword, in characters.
const SHORTEST: usize = 3;
/// How many a note must hold to bear on a prompt that has as many.
const NEEDED: usize = 2;

/// `word` in lowercase, without the accents of Latin letters, as FTS5's
/// `unicode61` tokenizer compares it by default.
fn folded(word: &str) -> String {
    let mut latin = false;
    word.nfd()
        .filter(|&c| {
            if is_combining_mark(c) {
                return !latin;
            }
            latin = c.is_ascii_alphabetic();
            true
        })
        .flat_map(char::to_lowercase)
        .nfc()
        .collect()
}

/// The words FTS5 indexes in `text`, where an underscore separates them.
fn tokens(text: &str) -> impl Iterator<Item = String> {
    words(text)
        .flat_map(|word| word.split('_'))
        .filter(|token| !token.is_empty())
        .map(folded)
}

/// Where `held` first has the tokens of `keyword` side by side, the last as
/// the start of one, as FTS5 finds `"rust_log"*`, using no word in `used`.
fn found<'a>(
    held: &'a [Vec<String>],
    keyword: &[String],
    used: &HashSet<&str>,
) -> Option<&'a [String]> {
    let (last, first) = keyword.split_last()?;
    held.iter()
        .flat_map(|field| field.windows(keyword.len()))
        .find(|window| {
            window
                .split_last()
                .is_some_and(|(end, start)| start == first && end.starts_with(last.as_str()))
                && window.iter().all(|word| !used.contains(word.as_str()))
        })
}

/// The words that say what a prompt is about: lowercase, each once, in order,
/// without short and common ones. Words that differ only in Latin accents are
/// the same one.
///
/// Search with [`Keywords::query`], then keep the notes that
/// [`bear`](Keywords::bear) on the prompt.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Keywords {
    /// Never empty.
    words: Vec<String>,
}

impl Keywords {
    /// `None` when nothing in `prompt` says what it is about.
    #[must_use]
    pub fn new(prompt: &str) -> Option<Self> {
        let mut kept: Vec<String> = Vec::new();
        for word in words(prompt) {
            if kept.len() == MOST {
                break;
            }
            let word = word.to_lowercase();
            if word.chars().count() < SHORTEST
                || COMMON.contains(&word.as_str())
                || kept.iter().any(|other| folded(other) == folded(&word))
            {
                continue;
            }
            kept.push(word);
        }
        (!kept.is_empty()).then_some(Self { words: kept })
    }

    pub fn iter(&self) -> impl Iterator<Item = &str> {
        self.words.iter().map(String::as_str)
    }

    #[must_use]
    pub fn query(&self) -> Query {
        Query {
            words: self.words.clone(),
        }
    }

    /// Whether a note with these `fields`, such as its name and its text,
    /// holds at least two of the keywords, or the only one there is. A word
    /// counts for one keyword, so `logs` is not both `log` and `logs`.
    ///
    /// Words match as in an FTS5 table with the default `unicode61`
    /// tokenizer, so a note that [`query`](Keywords::query) finds by a word
    /// counts that word here too.
    #[must_use]
    pub fn bear<'a>(&self, fields: impl IntoIterator<Item = &'a str>) -> bool {
        let held: Vec<Vec<String>> = fields
            .into_iter()
            .map(|field| tokens(field).collect())
            .collect();
        // The longest first: `logs` can be only itself, `log` many words.
        let mut keywords: Vec<Vec<String>> = self
            .words
            .iter()
            .map(|keyword| tokens(keyword).collect())
            .collect();
        keywords.sort_by_key(|keyword| Reverse(keyword.iter().map(String::len).sum::<usize>()));
        let mut used = HashSet::new();
        let mut count = 0;
        for keyword in &keywords {
            let Some(window) = found(&held, keyword, &used) else {
                continue;
            };
            used.extend(window.iter().map(String::as_str));
            count += 1;
        }
        count >= self.words.len().min(NEEDED)
    }
}
