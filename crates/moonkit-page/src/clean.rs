//! Untrusted text, made safe to show and to put in a prompt.

use unicode_segmentation::UnicodeSegmentation;

const ELLIPSIS: char = '\u{2026}';

/// Characters that show nothing, so they can change how the text around them
/// reads, or carry words of their own: direction marks and overrides, fillers,
/// byte order marks, tag characters and the rarer variation selectors.
fn hidden(c: char) -> bool {
    matches!(c,
        '\u{ad}' | '\u{34f}' | '\u{61c}' | '\u{115f}' | '\u{1160}' | '\u{17b4}' | '\u{17b5}'
        | '\u{180b}'..='\u{180f}' | '\u{200b}' | '\u{200e}' | '\u{200f}'
        | '\u{202a}'..='\u{202e}' | '\u{2060}'..='\u{206f}' | '\u{3164}'
        | '\u{fe00}'..='\u{fe0d}' | '\u{feff}' | '\u{ffa0}' | '\u{fff0}'..='\u{fffb}'
        | '\u{1bca0}'..='\u{1bca3}' | '\u{1d173}'..='\u{1d17a}' | '\u{e0000}'..='\u{e0fff}')
}

/// Emoji and some scripts need these, one at a time.
fn joiner(c: char) -> bool {
    matches!(c, '\u{200c}' | '\u{200d}')
}

fn emoji_style(c: char) -> bool {
    matches!(c, '\u{fe0e}' | '\u{fe0f}')
}

/// `text` without hidden characters. Joiners and emoji styles stay where they
/// have something to join or style: a run of them could spell out a message.
/// `text` holds only what is kept otherwise, or a character dropped later
/// could stand between two of a run.
fn seen(text: impl Iterator<Item = char>) -> impl Iterator<Item = char> {
    let mut before = None;
    text.filter(move |&c| {
        let keep = match before {
            _ if hidden(c) => false,
            None => !joiner(c) && !emoji_style(c),
            Some(before) if joiner(before) => !joiner(c) && !emoji_style(c),
            Some(before) => !(emoji_style(c) && emoji_style(before)),
        };
        if keep {
            before = Some(c).filter(|c| !c.is_whitespace());
        }
        keep
    })
}

/// One line: controls, breaks and runs of whitespace become single spaces, and
/// hidden characters go. It holds at most `limit` characters, cut between
/// graphemes, and ends with an ellipsis when anything was cut.
pub(crate) fn line(text: &str, limit: usize) -> String {
    let spaced: String = seen(text.chars().map(|c| {
        if c.is_control() || c.is_whitespace() {
            ' '
        } else {
            c
        }
    }))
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
    let kept = |c: &char| !c.is_control() && !matches!(c, '\u{2028}' | '\u{2029}');
    seen(text.chars().filter(kept)).collect()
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
    fn characters_that_show_nothing_carry_no_message() {
        for c in "\u{ad}\u{34f}\u{3164}\u{206a}\u{fe01}\u{e0101}\u{e0041}".chars() {
            assert_eq!(line(&format!("a{c}b"), 50), "ab", "{:x}", u32::from(c));
            assert_eq!(raw(&format!("a{c}b")), "ab", "{:x}", u32::from(c));
        }
        assert_eq!(
            line("a\u{200c}\u{200d}\u{200d}b\u{fe0f}\u{fe0e}\u{fe0f}", 50),
            "a\u{200c}b\u{fe0f}"
        );
        assert_eq!(raw("a\u{2028}b"), "ab");
        // Nor with something dropped, or a space, between them.
        let apart = "a\u{200c}\u{2028}\u{200d}\u{7f}\u{200c}\u{ad}\u{200d}b";
        assert_eq!(raw(apart), "a\u{200c}b");
        assert_eq!(line(apart, 50), "a\u{200c} b");
    }

    #[test]
    fn emoji_and_joined_letters_stay_whole() {
        for whole in [
            "\u{2764}\u{fe0f}\u{200d}\u{1f525}",
            "\u{645}\u{6cc}\u{200c}\u{62e}",
        ] {
            assert_eq!(line(whole, 50), whole);
        }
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
