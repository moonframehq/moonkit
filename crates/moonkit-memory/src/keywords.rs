//! Which words of a prompt are worth looking notes up by, so a long one does
//! not find every note through a word such as "the".

use crate::{Query, query::words};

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

/// The words that say what a prompt is about: lowercase, each once, in order,
/// without short and common ones.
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
    pub fn new(prompt: &str) -> Option<Self> {
        let mut kept: Vec<String> = Vec::new();
        for word in words(prompt) {
            if kept.len() == MOST {
                break;
            }
            let word = word.to_lowercase();
            if word.chars().count() < SHORTEST
                || COMMON.contains(&word.as_str())
                || kept.contains(&word)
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

    pub fn query(&self) -> Query {
        Query {
            words: self.words.clone(),
        }
    }

    /// Whether a note with these `fields`, such as its name and its text,
    /// holds at least two of the keywords, or the only one there is.
    pub fn bear<'a>(&self, fields: impl IntoIterator<Item = &'a str>) -> bool {
        let held: Vec<String> = fields
            .into_iter()
            .flat_map(words)
            .map(str::to_lowercase)
            .collect();
        let found = self
            .words
            .iter()
            .filter(|keyword| held.iter().any(|word| word.starts_with(keyword.as_str())))
            .take(NEEDED)
            .count();
        found >= self.words.len().min(NEEDED)
    }
}
