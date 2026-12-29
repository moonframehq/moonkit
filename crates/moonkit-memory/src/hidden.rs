//! Characters a person does not see, though an agent reads them.

/// Whether `c` draws as nothing, or turns around what is beside it.
fn hidden(c: char) -> bool {
    matches!(c,
        '\u{ad}' | '\u{34f}' | '\u{61c}' | '\u{115f}'..='\u{1160}' | '\u{17b4}'..='\u{17b5}'
        | '\u{180b}'..='\u{180f}' | '\u{200b}'..='\u{200f}' | '\u{202a}'..='\u{202e}'
        | '\u{2060}'..='\u{206f}' | '\u{2800}' | '\u{3164}' | '\u{fe00}'..='\u{fe0f}'
        | '\u{feff}' | '\u{ffa0}' | '\u{fff0}'..='\u{fffb}' | '\u{1bca0}'..='\u{1bca3}'
        | '\u{1d173}'..='\u{1d17a}' | '\u{e0000}'..='\u{e0fff}')
}

fn joiner(c: char) -> bool {
    matches!(c, '\u{200c}' | '\u{200d}')
}

/// Draws the symbol before it as text or as an emoji.
fn style(c: char) -> bool {
    matches!(c, '\u{fe0e}' | '\u{fe0f}')
}

/// Letters that are emoji too, so a style may follow them.
fn letter_emoji(c: char) -> bool {
    matches!(
        c,
        'ℹ' | 'Ⓜ'
            | '🅰'
            | '🅱'
            | '🅾'
            | '🅿'
            | '🈁'
            | '🈂'
            | '🈚'
            | '🈯'
            | '🈷'
            | '㊗'
            | '㊙'
    )
}

/// Whether `c`, before `after`, is a control that hides or rewrites text on a
/// terminal. Line breaks and tabs are not: a carriage return is one only as
/// part of `\r\n`, as alone it lets what follows overwrite the line.
fn control(c: char, after: Option<char>) -> bool {
    match c {
        '\n' | '\t' => false,
        '\r' => after != Some('\n'),
        _ => c.is_control(),
    }
}

/// `text` as a person sees it: without characters that draw nothing or change
/// the direction of the text, and without terminal controls such as escape.
///
/// It removes only that. Use [`check`](crate::check) to refuse prompt markup,
/// overrides and secrets.
///
/// The joiners and styles that some scripts and emoji are written with stay,
/// one at a time and where they have something to join or style: a run of them
/// could spell a message. Line breaks and tabs stay.
#[must_use]
pub fn visible(text: &str) -> String {
    let mut kept = String::with_capacity(text.len());
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        let after = chars.peek().copied();
        if control(c, after) {
            continue;
        }
        if !hidden(c) || needed(c, kept.chars().next_back(), after) {
            kept.push(c);
        }
    }
    kept
}

/// Whether the hidden `c` does something between `before` and `after`.
fn needed(c: char, before: Option<char>, after: Option<char>) -> bool {
    let Some(before) = before else {
        return false;
    };
    if style(c) {
        // `1`, a style and U+20E3 are a keycap.
        let keycap =
            matches!(before, '0'..='9' | '#' | '*') && after.is_some_and(|c| c == '\u{20e3}');
        let symbol = !before.is_ascii()
            && !before.is_whitespace()
            && !hidden(before)
            && (!before.is_alphanumeric() || letter_emoji(before));
        return keycap || symbol;
    }
    let script = |c: char| !c.is_ascii() && !c.is_whitespace() && !c.is_control();
    joiner(c)
        && script(before)
        && (style(before) || !hidden(before))
        && after.is_some_and(|c| script(c) && !hidden(c))
}
