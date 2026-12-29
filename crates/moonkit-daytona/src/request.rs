use {
    crate::{Created, Error, Result, Sandbox, response},
    serde::Serialize,
};

/// HTTP verbs used by the sandbox lifecycle.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Method {
    /// Read one sandbox or list sandboxes.
    Get,
    /// Create or start a sandbox.
    Post,
    /// Destroy a sandbox.
    Delete,
}

/// A prepared operation with a fixed response type. Contains no endpoint or headers.
#[derive(Debug)]
#[must_use]
pub struct Request<T> {
    method: Method,
    path: String,
    body: Option<Vec<u8>>,
    decode: fn(u16, &[u8]) -> Result<T>,
}

impl<T> Request<T> {
    /// Verb for the app's HTTP client.
    pub fn method(&self) -> Method {
        self.method
    }

    /// Path and query relative to the API root, including the leading slash.
    pub fn path(&self) -> &str {
        &self.path
    }

    /// Send these bytes as JSON when present. A bodyless POST sends no JSON.
    pub fn body(&self) -> Option<&[u8]> {
        self.body.as_deref()
    }

    /// Interpret status before parsing JSON. Successful start and delete
    /// replies need no bytes. Pass failure bodies even for delete.
    pub fn decode(&self, status: u16, body: &[u8]) -> Result<T> {
        (self.decode)(status, body)
    }

    fn create(payload: impl Serialize, decode: fn(u16, &[u8]) -> Result<T>) -> Result<Self> {
        Ok(Self {
            method: Method::Post,
            path: "/sandbox".into(),
            body: Some(serde_json::to_vec(&payload)?),
            decode,
        })
    }
}

fn success(status: u16, body: &[u8]) -> Result<()> {
    if (200..300).contains(&status) {
        return Ok(());
    }
    Err(Error::rejected(status, body))
}

/// Request up to 100 sandboxes. Accepts a page with `items` or a bare array.
pub fn list() -> Request<Vec<Sandbox>> {
    Request {
        method: Method::Get,
        path: "/sandbox?limit=100".into(),
        body: None,
        decode: |status, body| {
            success(status, body)?;
            response::sandboxes(body)
        },
    }
}

/// Create a named device with the `herdr.dev/device` ownership label.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Named<'a> {
    /// Required display name.
    pub name: &'a str,
    /// Omit to use the provider's default snapshot.
    pub snapshot: Option<&'a str>,
    /// Optional deployment target.
    pub target: Option<&'a str>,
}

impl Named<'_> {
    /// Build a create request requiring both ID and name in the reply.
    pub fn request(self) -> Result<Request<Sandbox>> {
        #[derive(Serialize)]
        struct Device<'a> {
            name: &'a str,
            #[serde(skip_serializing_if = "Option::is_none")]
            snapshot: Option<&'a str>,
            #[serde(skip_serializing_if = "Option::is_none")]
            target: Option<&'a str>,
            labels: std::collections::BTreeMap<&'static str, &'static str>,
        }
        Request::create(
            Device {
                name: self.name,
                snapshot: self.snapshot,
                target: self.target,
                labels: [("herdr.dev/device", "true")].into(),
            },
            |status, body| {
                success(status, body)?;
                Ok(serde_json::from_slice(body)?)
            },
        )
    }
}

/// Create an unnamed sandbox for the toolbox. All fields may be omitted.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Image<'a> {
    /// Container image.
    pub image: Option<&'a str>,
    /// Optional deployment target.
    pub target: Option<&'a str>,
    /// Sent as the `code-toolbox-language` label only when present.
    pub language: Option<&'a str>,
}

impl Image<'_> {
    /// Build a create request accepting an ID-only reply.
    pub fn request(self) -> Result<Request<Created>> {
        #[derive(Serialize)]
        struct Toolbox<'a> {
            #[serde(skip_serializing_if = "Option::is_none")]
            image: Option<&'a str>,
            #[serde(skip_serializing_if = "Option::is_none")]
            target: Option<&'a str>,
            #[serde(skip_serializing_if = "Option::is_none")]
            labels: Option<std::collections::BTreeMap<&'static str, &'a str>>,
        }
        Request::create(
            Toolbox {
                image: self.image,
                target: self.target,
                labels: self
                    .language
                    .map(|lang| [("code-toolbox-language", lang)].into()),
            },
            |status, body| {
                success(status, body)?;
                Created::decode(body)
            },
        )
    }
}

/// Which unsuccessful delete responses count as an already absent sandbox.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Missing {
    /// Sheprd accepts any HTTP 404 and no other failure.
    Status404,
    /// Moltis accepts any failure containing literal lowercase `not found`
    /// in the response text, even for a status other than 404.
    BodyNotFound,
}

/// A validated path segment, borrowed only while building requests.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SandboxId<'a>(&'a str);

impl<'a> SandboxId<'a> {
    /// Accept 1–128 ASCII letters, digits, hyphens or underscores.
    /// Percent escapes are rejected, never interpreted or double encoded.
    pub fn new(id: &'a str) -> Result<Self> {
        if !(1..=128).contains(&id.len())
            || !id
                .bytes()
                .all(|c| c.is_ascii_alphanumeric() || c == b'_' || c == b'-')
        {
            return Err(Error::InvalidId);
        }
        Ok(Self(id))
    }

    /// Validated segment for app-owned routes.
    pub fn as_str(self) -> &'a str {
        self.0
    }

    /// Read a named sandbox. A 404 becomes [`Error::Deleted`].
    pub fn get(self) -> Request<Sandbox> {
        Request {
            method: Method::Get,
            path: format!("/sandbox/{}", self.0),
            body: None,
            decode: |status, body| {
                if status == 404 {
                    return Err(Error::Deleted);
                }
                success(status, body)?;
                Ok(serde_json::from_slice(body)?)
            },
        }
    }

    /// Ask Daytona to start a sandbox. Acceptance does not imply readiness.
    pub fn start(self) -> Request<()> {
        Request {
            method: Method::Post,
            path: format!("/sandbox/{}/start", self.0),
            body: None,
            decode: success,
        }
    }

    /// Request deletion using the caller's rule for already absent resources.
    pub fn delete(self, missing: Missing) -> Request<()> {
        Request {
            method: Method::Delete,
            path: format!("/sandbox/{}", self.0),
            body: None,
            decode: match missing {
                Missing::Status404 => |status, body| {
                    if status == 404 {
                        return Ok(());
                    }
                    success(status, body)
                },
                Missing::BodyNotFound => |status, body| {
                    if (200..300).contains(&status)
                        || String::from_utf8_lossy(body).contains("not found")
                    {
                        return Ok(());
                    }
                    Err(Error::rejected(status, body))
                },
            },
        }
    }
}
