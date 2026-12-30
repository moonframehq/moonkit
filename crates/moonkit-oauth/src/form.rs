use {
    crate::Client,
    secrecy::{ExposeSecret, SecretString},
    std::fmt,
    url::Url,
};

/// A form to POST as `application/x-www-form-urlencoded`. Follow no redirect:
/// it would take the secrets in it elsewhere.
#[must_use]
pub struct Form {
    url: Url,
    pairs: Vec<(&'static str, SecretString)>,
}

impl Form {
    pub(crate) fn new(
        url: &Url,
        client: &Client,
        pairs: impl IntoIterator<Item = (&'static str, SecretString)>,
    ) -> Self {
        let mut all = vec![("client_id", client.id().into())];
        all.extend(pairs);
        all.extend(
            client
                .secret()
                .map(|secret| ("client_secret", secret.clone())),
        );
        Self {
            url: url.clone(),
            pairs: all,
        }
    }

    pub(crate) fn with_resources<'a>(
        mut self,
        resources: impl IntoIterator<Item = &'a str>,
    ) -> Self {
        self.pairs.extend(
            resources
                .into_iter()
                .map(|resource| ("resource", resource.into())),
        );
        self
    }

    /// Where to send it.
    pub fn url(&self) -> &Url {
        &self.url
    }

    /// Its fields, secrets included.
    pub fn pairs(&self) -> impl Iterator<Item = (&'static str, &str)> {
        self.pairs
            .iter()
            .map(|(key, value)| (*key, value.expose_secret()))
    }
}

impl fmt::Debug for Form {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let keys: Vec<_> = self.pairs.iter().map(|(key, _)| key).collect();
        f.debug_struct("Form")
            .field("url", &self.url.as_str())
            .field("fields", &keys)
            .finish()
    }
}
