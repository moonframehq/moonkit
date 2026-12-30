use {
    crate::{Client, Error, Form, Result},
    secrecy::SecretString,
    url::Url,
};

/// Where to sign in, and whose answers to believe.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Server {
    pub(crate) authorize: Url,
    pub(crate) token: Url,
    pub(crate) revoke: Option<Url>,
    pub(crate) issuer: Issuer,
    pub(crate) rotates: bool,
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
            (Self::MicrosoftTenant, Some(given)) => Url::parse(given).is_ok_and(|url| {
                url.scheme() == "https"
                    && url.host_str() == Some("login.microsoftonline.com")
                    && url.path().ends_with("/v2.0")
            }),
        }
    }
}

/// An address a secret may be sent to.
pub(crate) fn https(address: &str) -> Result<Url> {
    let url = Url::parse(address).map_err(|_| Error::Address)?;
    if url.scheme() != "https"
        || url.host_str().is_none()
        || !url.username().is_empty()
        || url.password().is_some()
        || url.fragment().is_some()
    {
        return Err(Error::Address);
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
