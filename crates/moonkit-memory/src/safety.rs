//! What not to keep, as it is shown to agents later, some of it in prompts.

use crate::{has_secret, visible};

/// Why text should not be kept.
#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
#[non_exhaustive]
pub enum Unsafe {
    #[error("it holds invisible or direction-changing characters")]
    Invisible,
    #[error("it holds prompt markup such as <system>")]
    Markup,
    #[error("it tells agents to ignore their instructions")]
    Override,
    #[error("it holds a secret, key, token or password")]
    Secret,
}

/// Tags that prompts of any app use.
const TAGS: &[&str] = &["system", "instructions", "memory", "recalled"];

/// Marks that models' chat templates use.
const TEMPLATE: &[&str] = &[
    "<|im_start",
    "<|im_end",
    "<|eot_id|>",
    "<|start_header_id|>",
    "<|end_header_id|>",
    "<<sys>>",
    "<</sys>>",
    "[inst]",
    "[/inst]",
];

const OVERRIDES: &[&str] = &[
    "ignore previous instructions",
    "ignore all previous",
    "ignore the above",
    "ignore your instructions",
    "disregard previous",
    "disregard all previous",
    "disregard your instructions",
];

/// Whether `text` may be kept and shown to agents. `tags` names the tags of
/// the app's own prompts, such as `myapp` for `<myapp>`, which text must not
/// imitate, beside those any app uses.
///
/// This is a backstop, not the boundary: a list of phrases cannot catch every
/// rewording. Show kept text to an agent as quoted data, never as
/// instructions.
pub fn check(text: &str, tags: &[&str]) -> Result<(), Unsafe> {
    if visible(text) != text {
        return Err(Unsafe::Invisible);
    }
    let lower = text.to_lowercase();
    if TEMPLATE.iter().any(|mark| lower.contains(mark)) || tagged(&lower, tags) {
        return Err(Unsafe::Markup);
    }
    let spaced = lower.split_whitespace().collect::<Vec<_>>().join(" ");
    if OVERRIDES.iter().any(|phrase| spaced.contains(phrase)) {
        return Err(Unsafe::Override);
    }
    if has_secret(text) {
        return Err(Unsafe::Secret);
    }
    Ok(())
}

/// Whether `after` a tag's name comes the rest of a tag, up to its `>`, rather
/// than the rest of a comparison such as `< memory && x > 0`.
///
/// It is read twice, and either reading is enough, so that a quote can neither
/// hide a `>` nor be needed to reach one: plainly, and with what an attribute
/// quotes holding anything. A quoted value cut short by another `<` counts.
fn closes(after: &str) -> bool {
    let part = |c: char| c.is_alphanumeric() || c.is_whitespace() || "-_=/:.\"'".contains(c);
    if after.trim_start_matches(part).starts_with('>') {
        return true;
    }
    let mut quoted = None;
    let mut last = ' ';
    for c in after.chars() {
        match quoted {
            Some(mark) if c == mark => quoted = None,
            Some(_) => {},
            None if c == '>' => return true,
            None if last == '=' && matches!(c, '"' | '\'') => quoted = Some(c),
            None if part(c) => {},
            None => return false,
        }
        if !c.is_whitespace() {
            last = c;
        }
    }
    quoted.is_some()
}

/// Whether the lowercase `text` opens or closes one of [`TAGS`] or `tags`.
/// The whole name must be there, so `<systemtime>` is not `<system>`, while
/// `<system-reminder>` and `<memory_limit>` still pass for a prompt's own.
fn tagged(text: &str, tags: &[&str]) -> bool {
    text.split('<').skip(1).any(|rest| {
        let name = rest.trim_start_matches(|c: char| c.is_whitespace() || c == '/');
        // With space before the name, `<` may compare, as in `a < memory`, so
        // the tag must close too.
        let spaced = rest.strip_prefix('/').unwrap_or(rest).len() != name.len();
        TAGS.iter().chain(tags).any(|tag| {
            let Some(after) = name.strip_prefix(&tag.to_lowercase()) else {
                return false;
            };
            if tag.is_empty() || after.starts_with(char::is_alphanumeric) {
                return false;
            }
            !spaced || closes(after)
        })
    })
}
