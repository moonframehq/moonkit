use {
    crate::{Error, Result},
    secrecy::{ExposeSecret, SecretString},
    serde::Deserialize,
};

/// An app as a server knows it.
#[derive(Clone, Debug)]
pub struct Client {
    id: String,
    secret: Option<SecretString>,
}

impl Client {
    /// An app without a secret, as a native one should be.
    pub fn public(id: impl Into<String>) -> Result<Self> {
        let id = id.into();
        if id.is_empty()
            || id.len() > 512
            || id.chars().any(|c| c.is_whitespace() || c.is_control())
        {
            return Err(Error::Client);
        }
        Ok(Self { id, secret: None })
    }

    /// An app with the secret that some servers, Google among them, give to
    /// desktop apps too. It proves nothing there, but is asked for.
    pub fn with_secret(id: impl Into<String>, secret: SecretString) -> Result<Self> {
        let text = secret.expose_secret();
        if text.is_empty() || text.len() > 4096 || text.chars().any(char::is_control) {
            return Err(Error::Client);
        }
        Ok(Self {
            secret: Some(secret),
            ..Self::public(id)?
        })
    }

    /// The JSON file Google Cloud offers for a client of type "Desktop app".
    /// One for a web app is refused. The addresses in it are not read: a file
    /// from elsewhere must not choose where the user's code is sent.
    pub fn from_google_file(bytes: &[u8]) -> Result<Self> {
        #[derive(Deserialize)]
        struct Download {
            installed: Installed,
        }
        #[derive(Deserialize)]
        struct Installed {
            client_id: String,
            client_secret: Option<SecretString>,
        }
        let Download { installed } = serde_json::from_slice(bytes).map_err(Error::ClientFile)?;
        if !installed.client_id.ends_with(".apps.googleusercontent.com") {
            return Err(Error::Client);
        }
        match installed.client_secret {
            Some(secret) => Self::with_secret(installed.client_id, secret),
            None => Self::public(installed.client_id),
        }
    }

    /// The ID, which is not a secret.
    pub fn id(&self) -> &str {
        &self.id
    }

    /// The secret, for the app to save with the grant.
    pub fn secret(&self) -> Option<&SecretString> {
        self.secret.as_ref()
    }
}
