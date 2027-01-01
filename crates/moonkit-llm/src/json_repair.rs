//! Best-effort JSON repair for malformed model output.
//!
//! Small models sometimes produce JSON with trailing commas, unbalanced braces,
//! or `//` comments. This module tries to salvage the value without pulling in
//! a heavy dependency.

/// Attempt to parse `input` as JSON, applying simple repairs when the initial
/// parse fails.
///
/// Repairs applied (in order):
/// 1. Strip `//` line comments.
/// 2. Remove trailing commas before `}` or `]`.
/// 3. Balance unclosed braces/brackets by appending the missing closers.
///
/// Returns `None` if the input cannot be salvaged.
#[must_use]
pub fn repair_json(input: &str) -> Option<serde_json::Value> {
    // Fast path: try exact parse first.
    if let Ok(v) = serde_json::from_str(input) {
        return Some(v);
    }

    repair_invalid_json(input)
}

pub(super) fn repair_invalid_json(input: &str) -> Option<serde_json::Value> {
    // Scan characters so repairs preserve UTF-8 in paths and arguments.
    let mut cleaned = String::with_capacity(input.len());
    let mut chars = input.chars().peekable();
    let mut in_string = false;
    let mut escape_next = false;
    let mut stack = Vec::new();
    let mut last_comma = None;
    while let Some(ch) = chars.next() {
        if in_string {
            cleaned.push(ch);
            if escape_next {
                escape_next = false;
            } else if ch == '\\' {
                escape_next = true;
            } else if ch == '"' {
                in_string = false;
            }
            continue;
        }
        if ch == '/' && chars.peek() == Some(&'/') {
            for c in chars.by_ref() {
                if c == '\n' {
                    cleaned.push(c);
                    break;
                }
            }
            continue;
        }
        if ch.is_ascii_whitespace() {
            cleaned.push(ch);
            continue;
        }
        match ch {
            '"' => in_string = true,
            '{' => stack.push('}'),
            '[' => stack.push(']'),
            '}' | ']' if stack.last() == Some(&ch) => {
                if let Some(offset) = last_comma {
                    cleaned.truncate(offset);
                }
                stack.pop();
            },
            _ => {},
        }
        last_comma = (ch == ',').then_some(cleaned.len());
        cleaned.push(ch);
    }
    if in_string {
        cleaned.push('"');
    }
    cleaned.extend(stack.into_iter().rev());
    serde_json::from_str(&cleaned).ok()
}
