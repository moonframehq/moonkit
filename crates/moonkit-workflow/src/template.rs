//! Text with the results of earlier steps in it. It is no language: no calls
//! and no arithmetic. A step that needs more is a code step.

use {
    crate::{Error, StepId, ValueError, id::INPUT},
    serde::{Deserialize, Serialize},
    serde_json::{Map, Value},
    std::{fmt, str::FromStr},
};

/// A place in an earlier step's result, or in what started the run:
/// `find.issues.0.title`, `input.path`, or `find` for all of it.
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(into = "String", try_from = "String")]
pub struct Reference {
    /// `None` is what started the run.
    step: Option<StepId>,
    path: Vec<String>,
}

impl Reference {
    /// The step it reads, or `None` for what started the run.
    #[must_use]
    pub fn step(&self) -> Option<&StepId> {
        self.step.as_ref()
    }

    /// The value it names.
    pub fn read<'a>(&self, results: &'a Results) -> Result<&'a Value, ValueError> {
        let source = self.step.as_ref().map_or(INPUT, StepId::as_str);
        let mut value = results.0.get(source);
        for key in &self.path {
            value = value.and_then(|value| match value {
                Value::Object(fields) => fields.get(key),
                Value::Array(items) => items.get(key.parse::<usize>().ok()?),
                Value::Null | Value::Bool(_) | Value::Number(_) | Value::String(_) => None,
            });
        }
        value.ok_or_else(|| ValueError::Missing(self.clone()))
    }
}

impl FromStr for Reference {
    type Err = Error;

    fn from_str(text: &str) -> Result<Self, Error> {
        let bad = || Error::Reference(text.to_owned());
        let mut parts = text.trim().split('.');
        let step = match parts.next().ok_or_else(bad)? {
            INPUT => None,
            id => Some(id.parse().map_err(|_| bad())?),
        };
        let path = parts.map(str::to_owned).collect::<Vec<_>>();
        let plain = |key: &String| {
            !key.is_empty() && !key.contains(|c: char| c.is_whitespace() || "{}".contains(c))
        };
        if !path.iter().all(plain) {
            return Err(bad());
        }
        Ok(Self { step, path })
    }
}

impl TryFrom<String> for Reference {
    type Error = Error;

    fn try_from(text: String) -> Result<Self, Error> {
        text.parse()
    }
}

impl From<Reference> for String {
    fn from(reference: Reference) -> Self {
        reference.to_string()
    }
}

impl fmt::Display for Reference {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.step.as_ref().map_or(INPUT, StepId::as_str))?;
        self.path.iter().try_for_each(|key| write!(f, ".{key}"))
    }
}

/// What a run has so far: each finished step's result by its id, and what
/// started the run as `input`.
#[derive(Clone, Debug, PartialEq)]
pub struct Results(Map<String, Value>);

impl Results {
    #[must_use]
    pub fn new(input: Value) -> Self {
        Self(Map::from_iter([(INPUT.to_owned(), input)]))
    }

    pub fn insert(&mut self, step: &StepId, result: Value) {
        self.0.insert(step.to_string(), result);
    }

    /// One object, as a code step is given it.
    #[must_use]
    pub fn into_value(self) -> Value {
        Value::Object(self.0)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum Part {
    Text(String),
    Reference(Reference),
}

/// Text with `{{references}}`: `Summarize: {{find.issues}}`. Two braces
/// always open a reference.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(into = "String", try_from = "String")]
pub struct Template(Vec<Part>);

impl Template {
    pub fn references(&self) -> impl Iterator<Item = &Reference> {
        self.0.iter().filter_map(|part| match part {
            Part::Text(_) => None,
            Part::Reference(reference) => Some(reference),
        })
    }

    /// The text with each reference's value in its place: text as it is, and
    /// anything else as JSON.
    pub fn render(&self, results: &Results) -> Result<String, Error> {
        self.render_with(results, |_, value| value)
    }

    /// As [`Self::render`], with each value passed through `mark`: to quote
    /// what a step fetched, for a reader that could take it for orders.
    pub fn render_with(
        &self,
        results: &Results,
        mark: impl Fn(&Reference, String) -> String,
    ) -> Result<String, Error> {
        let mut text = String::new();
        for part in &self.0 {
            match part {
                Part::Text(words) => text.push_str(words),
                Part::Reference(reference) => {
                    let value = reference.read(results)?;
                    let value = value
                        .as_str()
                        .map_or_else(|| value.to_string(), str::to_owned);
                    text.push_str(&mark(reference, value));
                },
            }
        }
        Ok(text)
    }
}

impl FromStr for Template {
    type Err = Error;

    fn from_str(text: &str) -> Result<Self, Error> {
        let mut parts = Vec::new();
        let mut rest = text;
        while let Some((before, after)) = rest.split_once("{{") {
            let (inside, after) = after.split_once("}}").ok_or(Error::Unclosed)?;
            if !before.is_empty() {
                parts.push(Part::Text(before.to_owned()));
            }
            parts.push(Part::Reference(inside.parse()?));
            rest = after;
        }
        if !rest.is_empty() {
            parts.push(Part::Text(rest.to_owned()));
        }
        Ok(Self(parts))
    }
}

impl TryFrom<String> for Template {
    type Error = Error;

    fn try_from(text: String) -> Result<Self, Error> {
        text.parse()
    }
}

impl From<Template> for String {
    fn from(template: Template) -> Self {
        template.to_string()
    }
}

impl fmt::Display for Template {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.0.iter().try_for_each(|part| match part {
            Part::Text(text) => f.write_str(text),
            Part::Reference(reference) => write!(f, "{{{{{reference}}}}}"),
        })
    }
}
