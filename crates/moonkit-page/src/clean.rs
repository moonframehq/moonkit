//! Untrusted text, made safe to show and to put in a prompt.

use unicode_segmentation::UnicodeSegmentation;

const ELLIPSIS: char = '\u{2026}';

/// Characters that change how the text around them reads without being seen:
/// direction marks and overrides, the byte order mark, and tag characters.
fn hidden(c: char) -> bool {
    matches!(c,
        '\u{061c}' | '\u{200b}' | '\u{200e}' | '\u{200f}' | '\u{202a}'..='\u{202e}'
        | '\u{2060}'..='\u{2069}' | '\u{feff}' | '\u{e0000}'..='\u{e007f}')
}

/// One line: controls, breaks and runs of whitespace become single spaces, and
/// hidden characters go. It holds at most `limit` characters, cut between
/// graphemes, and ends with an ellipsis when anything was cut.
pub(crate) fn line(text: &str, limit: usize) -> String {
    let spaced: String = text
        .chars()
        .filter(|c| !hidden(*c))
        .map(|c| {
            if c.is_control() || c.is_whitespace() {
                ' '
            } else {
                c
            }
        })
        .collect();
    let joined = spaced.split_whitespace().collect::<Vec<_>>().join(" ");
    cut(joined, limit)
}

/// [`line`] for each line, without the empty ones, to `limit` characters in all.
pub(crate) fn lines(text: &str, limit: usize) -> String {
    let kept: Vec<String> = text
        .lines()
        .map(|one| line(one, limit))
        .filter(|one| !one.is_empty())
        .collect();
    cut(kept.join("\n"), limit)
}

fn cut(mut text: String, limit: usize) -> String {
    let mut used = 0;
    for (start, grapheme) in text.grapheme_indices(true) {
        used += grapheme.chars().count();
        if used > limit {
            text.truncate(start);
            text.push(ELLIPSIS);
            return text;
        }
    }
    text
}

/// Text as it is, without controls and hidden characters: for JSON on one line.
pub(crate) fn raw(text: &str) -> String {
    text.chars()
        .filter(|c| !c.is_control() && !hidden(*c))
        .collect()
}

/// A tag or role: lowercase ASCII letters, digits and dashes.
pub(crate) fn word(text: &str) -> String {
    let word: String = text
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || *c == '-')
        .take(32)
        .collect();
    if word.is_empty() {
        return "element".to_owned();
    }
    word.to_ascii_lowercase()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_line_has_no_breaks_controls_or_hidden_characters() {
        assert_eq!(
            line(" a\n\tb\u{1b}[31m\u{202e}c\u{e0041} ", 50),
            "a b [31mc"
        );
        assert_eq!(line("\n\u{200b}", 50), "");
    }

    #[test]
    fn a_cut_never_splits_a_character() {
        assert_eq!(line("abcd", 4), "abcd");
        assert_eq!(line("abcde", 4), "abcd\u{2026}");
        assert_eq!(line("ae\u{301}", 2), "a\u{2026}");
    }

    #[test]
    fn lines_keep_their_breaks() {
        assert_eq!(
            lines("One\n\n  Two  words\r\nThree", 100),
            "One\nTwo words\nThree"
        );
    }
}
