use {
    crate::{Error, Reference, Results},
    serde::{Deserialize, Serialize},
    serde_json::{Number, Value},
};

/// The way a question went, and the links that follow it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Branch {
    Yes,
    No,
}

impl From<bool> for Branch {
    fn from(yes: bool) -> Self {
        if yes {
            Self::Yes
        } else {
            Self::No
        }
    }
}

/// A question about one value: `{ "value": "find.issues", "is": "not-empty" }`
/// or `{ "value": "find.count", "is": { "above": 3 } }`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Condition {
    pub value: Reference,
    pub is: Test,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
#[non_exhaustive]
pub enum Test {
    /// Nothing there: null, or text, a list or an object with nothing in it.
    Empty,
    NotEmpty,
    Equals(Value),
    NotEquals(Value),
    /// Text with this in it, or a list with an item equal to it.
    Contains(String),
    Above(Number),
    Below(Number),
}

impl Condition {
    /// An error when the value is not there, or is not what the test is
    /// about: a wrong question is never a quiet no.
    pub fn ask(&self, results: &Results) -> Result<Branch, Error> {
        let value = self.value.read(results)?;
        let yes = match &self.is {
            Test::Empty => is_empty(value),
            Test::NotEmpty => !is_empty(value),
            Test::Equals(other) => equal(value, other),
            Test::NotEquals(other) => !equal(value, other),
            Test::Contains(part) => match value {
                Value::String(text) => text.contains(part.as_str()),
                Value::Array(items) => items.iter().any(|item| item.as_str() == Some(part)),
                Value::Null | Value::Bool(_) | Value::Number(_) | Value::Object(_) => {
                    return Err(Error::NotAContainer(self.value.clone()));
                },
            },
            Test::Above(limit) => self.number(value)? > limit.as_f64().unwrap_or(f64::NAN),
            Test::Below(limit) => self.number(value)? < limit.as_f64().unwrap_or(f64::NAN),
        };
        Ok(yes.into())
    }

    fn number(&self, value: &Value) -> Result<f64, Error> {
        value
            .as_f64()
            .ok_or_else(|| Error::NotANumber(self.value.clone()))
    }
}

fn is_empty(value: &Value) -> bool {
    match value {
        Value::Null => true,
        Value::String(text) => text.is_empty(),
        Value::Array(items) => items.is_empty(),
        Value::Object(fields) => fields.is_empty(),
        Value::Bool(_) | Value::Number(_) => false,
    }
}

/// `3` and `3.0` are the same number, which `Value` itself says they are not.
fn equal(one: &Value, other: &Value) -> bool {
    match (one, other) {
        (Value::Number(one), Value::Number(other)) => {
            one == other || one.as_f64() == other.as_f64()
        },
        _ => one == other,
    }
}
