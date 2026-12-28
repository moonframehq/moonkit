//! Estimated cost of token usage at each provider's public API prices, in
//! US dollars. Plans do not bill this way; the estimate says what the same
//! work would cost on the API. A model this table does not know is
//! unpriced and left out of every cost, never guessed.
//!
//! Prices are per million tokens and matched by the longest model name
//! prefix, so dated or suffixed ids (`claude-sonnet-4-5-20250929`,
//! `gpt-5-codex`) find their family. Another version does not: `gpt-5.9` is
//! unpriced, not a `gpt-5`, until it has a line of its own here.
//!
//! Some models cost more for a long prompt, such as Claude Haiku 5.5 above
//! 100,000 tokens. Counts that are already added up do not say how long each
//! prompt was, so the lower price is used and the estimate can be too low.

use {
    crate::{Speed, Tokens},
    serde::{Deserialize, Serialize},
    std::ops::AddAssign,
};

/// One family's prices, US dollars per million tokens.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Price {
    pub input: f64,
    pub output: f64,
    pub cache_read: f64,
    pub cache_write_5m: f64,
    pub cache_write_1h: f64,
    /// How much fast mode multiplies every price, where the model has it.
    pub fast: Option<f64>,
}

/// Cost by token type, US dollars.
#[derive(Clone, Copy, Debug, Default, Deserialize, PartialEq, Serialize)]
#[serde(default, deny_unknown_fields)]
pub struct Cost {
    pub input: f64,
    pub cache_write: f64,
    pub cache_read: f64,
    pub output: f64,
}

impl Cost {
    #[must_use]
    pub fn total(&self) -> f64 {
        self.input + self.cache_write + self.cache_read + self.output
    }
}

impl AddAssign for Cost {
    fn add_assign(&mut self, other: Self) {
        self.input += other.input;
        self.cache_write += other.cache_write;
        self.cache_read += other.cache_read;
        self.output += other.output;
    }
}

const fn anthropic(input: f64, output: f64, cache_read: f64, fast: Option<f64>) -> Price {
    Price {
        input,
        output,
        cache_read,
        cache_write_5m: input * 1.25,
        cache_write_1h: input * 2.,
        fast,
    }
}

/// OpenAI and Google bill cache writes as plain input.
const fn plain(input: f64, output: f64, cache_read: f64) -> Price {
    Price {
        input,
        output,
        cache_read,
        cache_write_5m: input,
        cache_write_1h: input,
        fast: None,
    }
}

/// Longest prefix first is not required: [`price`] picks the longest match.
const PRICES: &[(&str, Price)] = &[
    ("claude-fable-5-2", anthropic(8., 40., 0.2, Some(2.))),
    ("claude-fable-5-1", anthropic(10., 50., 0.25, None)),
    ("claude-fable-5", anthropic(10., 50., 1., None)),
    ("claude-mythos-5-2", anthropic(8., 40., 0.2, Some(2.))),
    ("claude-mythos-5-1", anthropic(10., 50., 0.25, None)),
    ("claude-mythos-5", anthropic(10., 50., 1., None)),
    ("claude-opus-5-6", anthropic(4., 20., 0.2, Some(2.))),
    ("claude-opus-5-5", anthropic(4., 20., 0.2, Some(2.))),
    ("claude-opus-5", anthropic(5., 25., 0.5, Some(2.))),
    ("claude-opus-4-8", anthropic(5., 25., 0.5, None)),
    ("claude-opus-4-7", anthropic(5., 25., 0.5, None)),
    ("claude-opus-4-6", anthropic(5., 25., 0.5, Some(6.))),
    ("claude-opus-4-5", anthropic(5., 25., 0.5, None)),
    ("claude-opus-4-1", anthropic(15., 75., 1.5, None)),
    ("claude-opus-4", anthropic(15., 75., 1.5, None)),
    ("claude-3-opus", anthropic(15., 75., 1.5, None)),
    ("claude-sonnet-5-6", anthropic(2., 10., 0.1, None)),
    ("claude-sonnet-5-5", anthropic(2., 10., 0.1, None)),
    ("claude-sonnet-5", anthropic(2., 10., 0.2, None)),
    ("claude-sonnet-4-6", anthropic(3., 15., 0.3, None)),
    ("claude-sonnet-4-5", anthropic(3., 15., 0.3, None)),
    ("claude-sonnet-4", anthropic(3., 15., 0.3, None)),
    ("claude-3-7-sonnet", anthropic(3., 15., 0.3, None)),
    ("claude-3-5-sonnet", anthropic(3., 15., 0.3, None)),
    ("claude-haiku-5-5", anthropic(0.1, 0.5, 0.01, None)),
    ("claude-haiku-4-5", anthropic(1., 5., 0.1, None)),
    ("claude-3-5-haiku", anthropic(0.8, 4., 0.08, None)),
    ("claude-3-haiku", anthropic(0.25, 1.25, 0.03, None)),
    ("gpt-6.3-astra", plain(8., 40., 0.4)),
    ("gpt-6.2-astra", plain(8., 40., 0.4)),
    ("gpt-6.2-sol", plain(2., 10., 0.1)),
    ("gpt-6.1-terra", plain(1., 5., 0.05)),
    ("gpt-6.1-sol", plain(2., 10., 0.1)),
    ("gpt-6-astra", plain(10., 50., 1.)),
    ("gpt-6-sol", plain(2., 10., 0.2)),
    ("gpt-6-luna", plain(0.1, 0.5, 0.01)),
    ("gpt-5.6-sol", plain(5., 30., 0.5)),
    ("gpt-5.6-terra", plain(2., 12., 0.2)),
    ("gpt-5.6-luna", plain(0.2, 1.2, 0.02)),
    ("gpt-5-mini", plain(0.25, 2., 0.025)),
    ("gpt-5-nano", plain(0.05, 0.4, 0.005)),
    ("gpt-5", plain(1.25, 10., 0.125)),
    ("gpt-4.1", plain(2., 8., 0.5)),
    ("gpt-4o", plain(2.5, 10., 1.25)),
    ("o3", plain(2., 8., 0.5)),
    ("o4-mini", plain(1.1, 4.4, 0.275)),
    ("gemini-4-carbon", plain(4., 20., 0.2)),
    ("gemini-4-argon", plain(4., 20., 0.2)),
    ("gemini-4-neon", plain(3., 15., 0.15)),
    ("gemini-4-hydrogen", plain(1.5, 7.5, 0.075)),
    ("gemini-helium", plain(1.5, 7.5, 0.075)),
    ("gemini-3.8-flash", plain(0.75, 3.75, 0.075)),
    ("gemini-3.1-pro", plain(2., 12., 0.1)),
    ("gemini-2.5-pro", plain(1.25, 10., 0.31)),
    ("gemini-2.5-flash", plain(0.3, 2.5, 0.075)),
];

/// The model's bare id: lowercase, without a provider or region prefix
/// such as `anthropic/` or `us.anthropic.`. Some tools write a Claude version
/// with a dot, `claude-opus-5.5`, where Anthropic has a dash.
fn bare(model: &str) -> String {
    let model = model.trim().to_ascii_lowercase();
    let model = model.rsplit('/').next().unwrap_or_default();
    match model.find("claude-") {
        Some(start) => model[start..].replace('.', "-"),
        None => model.to_owned(),
    }
}

/// The prices of `model`, if known.
#[must_use]
pub fn price(model: &str) -> Option<Price> {
    priced(model).map(|(_, price)| price)
}

/// The priced family `model` belongs to, such as `claude-opus-5-5` for
/// `claude-opus-5-5-20261001`.
#[must_use]
pub fn family(model: &str) -> Option<&'static str> {
    priced(model).map(|(family, _)| family)
}

/// Every priced family, newest of each line first as the table lists them.
pub fn families() -> impl Iterator<Item = &'static str> {
    PRICES.iter().map(|(family, _)| *family)
}

fn priced(model: &str) -> Option<(&'static str, Price)> {
    let model = bare(model);
    PRICES
        .iter()
        .filter(|(prefix, _)| model.strip_prefix(prefix).is_some_and(same_version))
        .max_by_key(|(prefix, _)| prefix.len())
        .map(|(family, price)| (*family, *price))
}

/// Whether what follows a family's name leaves it the same version: nothing, a
/// date, or a word. One or two digits, as in `-6` or `.4`, are a version of
/// their own, which may have another price. `-0` is the family itself.
fn same_version(rest: &str) -> bool {
    let Some(separator) = rest.chars().next() else {
        return true;
    };
    if !matches!(separator, '-' | '@' | '.' | '_' | ':' | '[') {
        return false;
    }
    if !matches!(separator, '-' | '.' | '_') {
        return true;
    }
    let rest = &rest[separator.len_utf8()..];
    let digits = rest.bytes().take_while(u8::is_ascii_digit).count();
    let ends = rest[digits..]
        .chars()
        .next()
        .is_none_or(|next| !next.is_alphanumeric());
    !((1..=2).contains(&digits) && ends && !rest.starts_with('0'))
}

impl Price {
    fn scale(&self, speed: Speed) -> f64 {
        match speed {
            Speed::Fast => self.fast.unwrap_or(1.),
            Speed::Standard => 1.,
        }
    }

    /// What `tokens` cost at `speed`.
    #[must_use]
    pub fn cost(&self, tokens: &Tokens, speed: Speed) -> Cost {
        let m = self.scale(speed) / 1e6;
        Cost {
            input: tokens.input as f64 * self.input * m,
            cache_write: (tokens.cache_write_5m as f64 * self.cache_write_5m
                + tokens.cache_write_1h as f64 * self.cache_write_1h)
                * m,
            cache_read: tokens.cache_read as f64 * self.cache_read * m,
            output: tokens.output as f64 * self.output * m,
        }
    }

    /// What reading from the cache saved over reading the same input fresh.
    #[must_use]
    pub fn cache_savings(&self, tokens: &Tokens, speed: Speed) -> f64 {
        let m = self.scale(speed) / 1e6;
        tokens.cache_read as f64 * (self.input - self.cache_read).max(0.) * m
    }
}
