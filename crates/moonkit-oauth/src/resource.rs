use {
    crate::{Error, Result},
    fluent_uri::Uri,
    serde::Deserialize,
    std::{fmt, str::FromStr},
};

/// An absolute, fragment-free resource identifier (RFC 8707).
/// Equality and form encoding use the original spelling, including escapes.
#[derive(Clone, PartialEq, Eq, Hash, Deserialize)]
#[serde(try_from = "String")]
pub struct Resource(String);

impl TryFrom<String> for Resource {
    type Error = Error;

    fn try_from(value: String) -> Result<Self> {
        // A browser URL parser would repair invalid input and normalize identifiers.
        let uri = Uri::parse(value.as_str()).map_err(|_| Error::ResourceUri)?;
        if uri.fragment().is_some() {
            return Err(Error::ResourceUri);
        }
        Ok(Self(value))
    }
}

impl FromStr for Resource {
    type Err = Error;

    fn from_str(value: &str) -> Result<Self> {
        Self::try_from(value.to_owned())
    }
}

impl AsRef<str> for Resource {
    fn as_ref(&self) -> &str {
        &self.0
    }
}

impl fmt::Debug for Resource {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Resource(..)")
    }
}
