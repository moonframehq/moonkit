use {
    crate::{Reference, Results, ValueError},
    serde::{Deserialize, Serialize},
    serde_json::{Number, Value},
    std::cmp::Ordering,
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
    pub fn ask(&self, results: &Results) -> Result<Branch, ValueError> {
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
                    return Err(ValueError::NotAContainer(self.value.clone()));
                },
            },
            Test::Above(limit) => self.compare(value, limit)?.is_gt(),
            Test::Below(limit) => self.compare(value, limit)?.is_lt(),
        };
        Ok(yes.into())
    }

    fn compare(&self, value: &Value, limit: &Number) -> Result<Ordering, ValueError> {
        value
            .as_number()
            .and_then(|number| compare(number, limit))
            .ok_or_else(|| ValueError::NotANumber(self.value.clone()))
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
            one == other || compare(one, other) == Some(Ordering::Equal)
        },
        _ => one == other,
    }
}

/// All JSON i64 and u64 integers fit in i128. For mixed pairs truncate
/// the float toward zero, then use its fraction to break ties. A float
/// outside i128 saturates beyond either end of the JSON integer range.
fn compare(one: &Number, other: &Number) -> Option<Ordering> {
    fn mixed(integer: i128, float: f64) -> Ordering {
        integer.cmp(&(float as i128)).then_with(|| {
            if float.fract() > 0.0 {
                Ordering::Less
            } else if float.fract() < 0.0 {
                Ordering::Greater
            } else {
                Ordering::Equal
            }
        })
    }
    match (one.as_i128(), other.as_i128()) {
        (Some(a), Some(b)) => Some(a.cmp(&b)),
        (Some(a), None) => Some(mixed(a, other.as_f64()?)),
        (None, Some(b)) => Some(mixed(b, one.as_f64()?).reverse()),
        (None, None) => one.as_f64()?.partial_cmp(&other.as_f64()?),
    }
}
