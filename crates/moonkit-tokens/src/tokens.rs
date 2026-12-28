use {
    serde::{Deserialize, Serialize},
    std::ops::AddAssign,
};

/// How fast the provider served a reply. Fast mode costs a premium.
#[derive(
    Clone, Copy, Debug, Default, Deserialize, Eq, Hash, Ord, PartialEq, PartialOrd, Serialize,
)]
#[serde(rename_all = "snake_case")]
pub enum Speed {
    #[default]
    Standard,
    Fast,
}

impl Speed {
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Standard => "standard",
            Self::Fast => "fast",
        }
    }
}

/// A name no version here knows reads as standard, which adds no premium.
impl From<&str> for Speed {
    fn from(name: &str) -> Self {
        match name {
            "fast" => Self::Fast,
            _ => Self::Standard,
        }
    }
}

/// Tokens of one reply, or a sum of them, by how they are billed. `input` is
/// only input read neither from nor into the cache; `reasoning` is part of
/// `output`, not added to it.
#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[serde(default, deny_unknown_fields)]
pub struct Tokens {
    pub input: i64,
    pub cache_write_5m: i64,
    pub cache_write_1h: i64,
    pub cache_read: i64,
    pub output: i64,
    pub reasoning: i64,
}

impl Tokens {
    /// Every token the model read or wrote.
    #[must_use]
    pub fn processed(&self) -> i64 {
        self.input
            .saturating_add(self.cache_write())
            .saturating_add(self.cache_read)
            .saturating_add(self.output)
    }

    #[must_use]
    pub fn cache_write(&self) -> i64 {
        self.cache_write_5m.saturating_add(self.cache_write_1h)
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.processed() == 0
    }

    /// The counts of a log that may be damaged, made to add up: none below
    /// zero, and no more reasoning than output.
    #[must_use]
    pub fn clamped(self) -> Self {
        let output = self.output.max(0);
        Self {
            input: self.input.max(0),
            cache_write_5m: self.cache_write_5m.max(0),
            cache_write_1h: self.cache_write_1h.max(0),
            cache_read: self.cache_read.max(0),
            output,
            reasoning: self.reasoning.max(0).min(output),
        }
    }
}

/// Stops at the largest count rather than overflowing.
impl AddAssign for Tokens {
    fn add_assign(&mut self, other: Self) {
        self.input = self.input.saturating_add(other.input);
        self.cache_write_5m = self.cache_write_5m.saturating_add(other.cache_write_5m);
        self.cache_write_1h = self.cache_write_1h.saturating_add(other.cache_write_1h);
        self.cache_read = self.cache_read.saturating_add(other.cache_read);
        self.output = self.output.saturating_add(other.output);
        self.reasoning = self.reasoning.saturating_add(other.reasoning);
    }
}
