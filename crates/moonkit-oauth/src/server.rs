use {
    crate::{Client, Error, Form, Result},
    secrecy::SecretString,
    std::fmt,
    url::Url,
};

/// Where to sign in, and whose answers to believe.
#[derive(Clone, PartialEq, Eq)]
pub struct Server {
    pub(crate) authorize: Url,
    pub(crate) token: Url,
    pub(crate) revoke: Option<Url>,
    pub(crate) issuer: Issuer,
    pub(crate) rotates: bool,
}

impl fmt::Debug for Server {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Server")
            .field("rotates", &self.rotates)
            .finish_non_exhaustive()
    }
}

/// What the callback's `iss` (RFC 9207) must be, so that another server's
/// answer is not taken for this one's.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Issuer {
    /// The server says that it always names itself.
    Always(String),
    /// It may name itself.
    WhenGiven(String),
    /// Microsoft names the user's own tenant.
    MicrosoftTenant,
}

impl Issuer {
    pub(crate) fn accepts(&self, given: Option<&str>) -> bool {
        match (self, given) {
            (Self::Always(issuer), given) => given == Some(issuer),
            (Self::WhenGiven(_) | Self::MicrosoftTenant, None) => true,
            (Self::WhenGiven(issuer), Some(given)) => given == issuer,
            (Self::MicrosoftTenant, Some(given)) => given
                .strip_prefix("https://login.microsoftonline.com/")
                .and_then(|path| path.strip_suffix("/v2.0"))
                .is_some_and(tenant_id),
        }
    }
}

// The common v2 endpoint returns an issuer with a tenant GUID. Compare the
// original spelling so URL normalization cannot hide extra path components.
fn tenant_id(id: &str) -> bool {
    id.len() == 36
        && id.bytes().enumerate().all(|(i, byte)| match i {
            8 | 13 | 18 | 23 => byte == b'-',
            _ => byte.is_ascii_hexdigit(),
        })
}

pub(crate) const RESERVED: &[&str] = &[
    "client_id",
    "client_secret",
    "code",
    "code_challenge",
    "code_challenge_method",
    "code_verifier",
    "grant_type",
    "login_hint",
    "redirect_uri",
    "resource",
    "response_type",
    "scope",
    "state",
    "refresh_token",
    "token",
    "token_type_hint",
    "access_token",
    "client_name",
    "application_type",
    "redirect_uris",
    "grant_types",
    "response_types",
    "token_endpoint_auth_method",
];

/// An address a secret may be sent to.
pub(crate) fn https(address: &str) -> Result<Url> {
    let uri = fluent_uri::Uri::parse(address).map_err(|_| Error::Address)?;
    let authority = uri.authority().ok_or(Error::Address)?;
    if authority.userinfo().is_some() || authority.host().is_empty() {
        return Err(Error::Address);
    }
    let url = Url::parse(address).map_err(|_| Error::Address)?;
    if url.scheme() != "https"
        || url.host_str().is_none()
        || !url.username().is_empty()
        || url.password().is_some()
        || url.fragment().is_some()
    {
        return Err(Error::Address);
    }
    if url
        .query_pairs()
        .any(|(key, _)| RESERVED.contains(&key.as_ref()))
    {
        return Err(Error::Parameter);
    }
    Ok(url)
}

impl Server {
    /// Google accounts. Ask for `access_type=offline` in
    /// [`SignIn::extra`](crate::SignIn::extra), or access ends in an hour.
    pub fn google() -> Result<Self> {
        Ok(Self {
            authorize: https("https://accounts.google.com/o/oauth2/v2/auth")?,
            token: https("https://oauth2.googleapis.com/token")?,
            revoke: Some(https("https://oauth2.googleapis.com/revoke")?),
            issuer: Issuer::WhenGiven("https://accounts.google.com".into()),
            rotates: false,
        })
    }

    /// Personal and work Microsoft accounts. They want `localhost` in the
    /// callback, and have no way to take a token back.
    pub fn microsoft() -> Result<Self> {
        Ok(Self {
            authorize: https("https://login.microsoftonline.com/common/oauth2/v2.0/authorize")?,
            token: https("https://login.microsoftonline.com/common/oauth2/v2.0/token")?,
            revoke: None,
            issuer: Issuer::MicrosoftTenant,
            rotates: true,
        })
    }

    /// Refuses a callback that does not name this server, for one known to
    /// always do so that does not say it. Microsoft's stay as they are.
    pub fn always_named(mut self) -> Self {
        if let Issuer::WhenGiven(issuer) = self.issuer {
            self.issuer = Issuer::Always(issuer);
        }
        self
    }

    /// Whether a refresh token may stop working once it was used. True unless
    /// the server is known to keep them.
    pub fn rotates(&self) -> bool {
        self.rotates
    }

    /// Takes a token back, or nothing where the server has no such request.
    /// Pass the refresh token, which ends the access tokens made from it.
    pub fn revoke(&self, client: &Client, token: &SecretString) -> Option<Form> {
        let url = self.revoke.as_ref()?;
        let pairs = [
            ("token", token.clone()),
            ("token_type_hint", "refresh_token".into()),
        ];
        Some(Form::new(url, client, pairs))
    }
}
