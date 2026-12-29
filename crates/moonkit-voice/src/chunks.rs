//! Cuts an answer still arriving into pieces to read aloud, so speech starts
//! with the first sentence instead of waiting for the whole answer. The
//! first piece is one sentence, for a quick start; later ones gather
//! sentences up to a paragraph, so each request carries enough to sound
//! natural and the next downloads while one plays.

use crate::text::{
    LINK_WORDS, SCHEMES, is_table_separator, ordered_item, speakable_in, strip_markers,
};

/// How much text, in characters, the pieces after the first gather.
pub const GATHER: usize = 220;
/// Target limit for run-ons. Keep URLs and Markdown links intact
/// until the speech formatter can replace them.
pub const LONGEST: usize = 600;

/// The pieces of one answer. Hand it the whole text so far each time.
#[derive(Debug)]
pub struct SpeechChunks {
    /// How much of the answer was handed out, in characters.
    taken: usize,
    given: usize,
    link: String,
}

impl Default for SpeechChunks {
    fn default() -> Self {
        Self {
            taken: 0,
            given: 0,
            link: LINK_WORDS.to_owned(),
        }
    }
}

enum Link {
    Outside,
    Label,
    Target,
}

enum Snapshot {
    Growing,
    Complete,
}

impl SpeechChunks {
    /// Web addresses read as `link` instead of "a link".
    #[must_use]
    pub fn with_link_words(mut self, link: impl Into<String>) -> Self {
        self.link = link.into();
        self
    }

    /// The pieces now complete in `answer`, the whole text so far. Text that
    /// replaces what was taken rather than following it goes on from where
    /// it stands, so nothing is read twice.
    #[must_use]
    pub fn next(&mut self, answer: &str) -> Vec<String> {
        self.collect(answer, Snapshot::Growing)
    }

    /// The rest of `answer`, now complete.
    #[must_use]
    pub fn finish(&mut self, answer: &str) -> Vec<String> {
        self.collect(answer, Snapshot::Complete)
    }

    fn collect(&mut self, answer: &str, snapshot: Snapshot) -> Vec<String> {
        let characters: Vec<char> = answer.chars().collect();
        self.taken = self.taken.min(characters.len());
        // An edit can change the fence state even at the same character
        // count. Derive it from this snapshot without retaining past replies.
        let prefix = answer
            .char_indices()
            .nth(self.taken)
            .map_or(answer, |(at, _)| &answer[..at]);
        let mut in_code = prefix
            .lines()
            .filter(|line| line.trim_start().starts_with("```"))
            .count()
            % 2
            == 1;
        let mut pieces = Vec::new();
        while self.taken < characters.len() {
            let end = match (self.cut(&characters, self.taken), &snapshot) {
                (Some(end), _) => end,
                (None, Snapshot::Growing) => break,
                (None, Snapshot::Complete) => characters.len(),
            };
            let text: String = characters[self.taken..end].iter().collect();
            self.taken = end;
            let spoken = speakable_in(&text, &mut in_code, &self.link);
            if !spoken.is_empty() {
                pieces.push(spoken);
                self.given += 1;
            }
        }
        pieces
    }

    /// Where the piece starting at `start` ends, once it is complete.
    fn cut(&self, text: &[char], start: usize) -> Option<usize> {
        let want = if self.given == 0 {
            1
        } else {
            GATHER
        };
        let mut last_sentence = None;
        // Inside a link's `[label]` or `(target)`: no sentence ends there.
        let mut link = Link::Outside;
        let mut last_break = None;
        let mut extend_to_space = false;
        // Where the last table row ended: a run-on is never cut before it.
        let mut after_table = start;
        // Whether the line before was a table row: then any line with a
        // pipe is one too.
        let mut in_table = false;
        let mut index = start;
        while index < text.len() {
            if index == 0 || text[index - 1] == '\n' {
                link = Link::Outside;
                // A directive line, such as `::button[Yes! Open it](url)`,
                // or a table row is read whole or not at all: no sentence
                // ends inside it, and a table is never split from its
                // header, so it is still known for one and left out.
                if opens_directive(&text[index..]) {
                    let offset = text[index..].iter().position(|c| *c == '\n')?;
                    index += offset;
                    last_sentence = Some(index);
                } else if let Some(row) = table_row(&text[index..], in_table) {
                    in_table = true;
                    match row {
                        Row::Whole(length) => {
                            index += length;
                            after_table = index;
                            last_break = None;
                        },
                        Row::Arriving => return None,
                    }
                } else {
                    in_table = false;
                }
            }
            let character = text[index];
            // A blank line ends a paragraph: always a place to stop.
            if character == '\n' && text.get(index + 1) == Some(&'\n') {
                return Some(index + 2);
            }
            let inside_link = !matches!(link, Link::Outside);
            match character {
                '[' if matches!(link, Link::Outside) => link = Link::Label,
                ']' if matches!(link, Link::Label) => {
                    // A snapshot ending at ']' can still grow a target.
                    link = match text.get(index + 1)? {
                        '(' => Link::Target,
                        _ => Link::Outside,
                    };
                },
                ')' if matches!(link, Link::Target) => link = Link::Outside,
                c if c.is_whitespace() && matches!(link, Link::Outside) => {
                    last_break = Some(index + 1);
                },
                '.' | '!' | '?' if matches!(link, Link::Outside) => {
                    let next = index + 1;
                    // A sentence ends where a space or a new line follows,
                    // not in "v1.2"; the end of the text may not be its end
                    // yet.
                    if matches!(text.get(next), Some(' ' | '\n')) && !list_marker(text, index) {
                        last_sentence = Some(next);
                        if next - start >= want {
                            return Some(next);
                        }
                    }
                },
                _ => {},
            }
            if index - start >= LONGEST && index > after_table {
                if let Some(end) = last_sentence.or(last_break) {
                    return Some(end);
                }
                // When a link spans the limit, keep scanning to the first
                // outside space so punctuation stays with its label.
                extend_to_space |= inside_link || !matches!(link, Link::Outside);
                if !extend_to_space {
                    return run_on_end(text, after_table, index);
                }
            }
            index += 1;
        }
        None
    }
}

/// A numbered list starts a line, possibly after quotation or list marks.
fn list_marker(text: &[char], dot: usize) -> bool {
    if text[dot] != '.'
        || text.get(dot + 1) != Some(&' ')
        || dot == 0
        || !text[dot - 1].is_ascii_digit()
    {
        return false;
    }
    let start = text[..dot]
        .iter()
        .rposition(|c| *c == '\n')
        .map_or(0, |i| i + 1);
    let line: String = text[start..=dot + 1].iter().collect();
    ordered_item(strip_markers(line.trim_start())) == Some("")
}

/// No whitespace before the limit. A URL or even the start of its scheme
/// may straddle the cut. Wait for more input rather than exposing its tail.
fn run_on_end(text: &[char], from: usize, limit: usize) -> Option<usize> {
    // Compare only available characters so a partial scheme also waits.
    let address = (from..limit).any(|at| {
        text[at] == 'h'
            && SCHEMES
                .iter()
                .any(|scheme| scheme.chars().zip(&text[at..]).all(|(a, b)| a == *b))
    });
    if !address {
        return Some(limit);
    }
    text[limit..]
        .iter()
        .position(|c| c.is_whitespace())
        .map(|n| limit + n)
}

/// A table row at the start of a line.
enum Row {
    /// Complete, this long up to its newline.
    Whole(usize),
    /// Still arriving.
    Arriving,
}

/// Whether `line` is a table row: one starting with a pipe, a complete
/// separator row (`---|:--:`), or, `in_table`, any with a pipe. Other lines
/// with a pipe are text, cut at their sentences. A row that runs past
/// [`LONGEST`] without ending is text too, so it never holds up speech.
fn table_row(line: &[char], in_table: bool) -> Option<Row> {
    let end = line.iter().take(LONGEST).position(|c| *c == '\n');
    let shown: String = line[..end.unwrap_or(line.len().min(LONGEST))]
        .iter()
        .collect();
    let row = shown.trim_start().starts_with('|')
        || (in_table && shown.contains('|'))
        || (end.is_some() && is_table_separator(&shown));
    match end {
        _ if !row => None,
        Some(length) => Some(Row::Whole(length)),
        None if line.len() < LONGEST => Some(Row::Arriving),
        None => None,
    }
}

/// Whether `line` starts with a directive: `::`, indented three spaces at
/// most.
fn opens_directive(line: &[char]) -> bool {
    let indent = line.iter().take(4).take_while(|c| **c == ' ').count();
    indent <= 3 && line[indent..].starts_with(&[':', ':'])
}
