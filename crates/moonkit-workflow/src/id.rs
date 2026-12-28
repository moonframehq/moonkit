use {
    crate::Error,
    serde::{Deserialize, Serialize},
    std::{fmt, str::FromStr},
};

/// The name references use for what started the run, so no step has it.
pub(crate) const INPUT: &str = "input";

const MAX_LEN: usize = 64;

/// A step's name in its workflow: 1 to 64 of `a-z`, `0-9`, `-` and `_`, and
/// not `input`, which is what the run was started with.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(into = "String", try_from = "String")]
pub struct StepId(String);

impl StepId {
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl FromStr for StepId {
    type Err = Error;

    fn from_str(text: &str) -> Result<Self, Error> {
        Self::try_from(text.to_owned())
    }
}

impl TryFrom<String> for StepId {
    type Error = Error;

    fn try_from(text: String) -> Result<Self, Error> {
        let plain = |byte: u8| {
            byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'-' || byte == b'_'
        };
        let fits = !text.is_empty() && text.len() <= MAX_LEN && text.bytes().all(plain);
        if !fits || text == INPUT {
            return Err(Error::StepId(text));
        }
        Ok(Self(text))
    }
}

impl From<StepId> for String {
    fn from(id: StepId) -> Self {
        id.0
    }
}

impl fmt::Display for StepId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}
