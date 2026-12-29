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
const TEMPLATE: &[&str] = &["<|im_start", "<|im_end", "[inst]", "[/inst]"];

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
    let control = |c: char| c.is_control() && !matches!(c, '\n' | '\t' | '\r');
    if text.contains(control) || visible(text) != text {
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

/// Whether the lowercase `text` opens or closes one of [`TAGS`] or `tags`.
fn tagged(text: &str, tags: &[&str]) -> bool {
    text.split('<').skip(1).any(|rest| {
        let rest = rest.strip_prefix('/').unwrap_or(rest);
        TAGS.iter()
            .chain(tags)
            .any(|tag| !tag.is_empty() && rest.starts_with(&tag.to_lowercase()))
    })
}
