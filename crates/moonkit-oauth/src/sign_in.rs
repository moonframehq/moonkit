use {
    crate::{Client, Error, Form, Refusal, Resource, Result, Server},
    base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD},
    secrecy::{ExposeSecret, SecretString},
    sha2::{Digest, Sha256},
    std::{
        collections::{HashMap, HashSet},
        fmt,
    },
    url::Url,
};

/// Bytes for one sign-in, from the system's random source.
#[derive(Clone)]
pub struct Entropy {
    /// Proves, when the code is exchanged, that the same app asked for it.
    pub verifier: [u8; 32],
    /// Tells this sign-in's callback from a forged one.
    pub state: [u8; 32],
}

impl fmt::Debug for Entropy {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Entropy(..)")
    }
}

/// How the callback names this computer.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Loopback {
    /// `127.0.0.1`, which RFC 8252 recommends.
    Ipv4,
    /// `localhost`, for which alone Microsoft lets the port vary.
    Localhost,
}

// A leading double slash would name another host when joined to the redirect.
fn local_path(path: &str) -> bool {
    path.starts_with('/') && !path.starts_with("//")
}

pub(crate) fn validate_redirect(url: &Url) -> Result<()> {
    if url.scheme() != "http"
        || !matches!(url.host_str(), Some("127.0.0.1" | "localhost"))
        || !url.username().is_empty()
        || url.password().is_some()
        || url.port_or_known_default() == Some(0)
        || !local_path(url.path())
        || url.query().is_some()
        || url.fragment().is_some()
    {
        return Err(Error::Redirect);
    }
    Ok(())
}

impl Loopback {
    /// The callback on `port`. `path` starts with a single slash and has no query.
    pub fn redirect(self, port: u16, path: &str) -> Result<Url> {
        if port == 0 || !local_path(path) || path.contains(['?', '#', '\\']) {
            return Err(Error::Redirect);
        }
        let host = match self {
            Self::Ipv4 => "127.0.0.1",
            Self::Localhost => "localhost",
        };
        let url =
            Url::parse(&format!("http://{host}:{port}{path}")).map_err(|_| Error::Redirect)?;
        // Removing dot segments can expose a second slash.
        validate_redirect(&url)?;
        Ok(url)
    }
}

/// What to ask the user for.
#[derive(Clone)]
pub struct SignIn {
    /// The app that asks.
    pub client: Client,
    /// Where the browser brings the answer: see [`Loopback::redirect`].
    pub redirect: Url,
    /// The access to ask for.
    pub scopes: Vec<String>,
    /// The account to offer first.
    pub login_hint: Option<String>,
    /// The services the tokens are for (RFC 8707), where the server asks.
    pub resources: Vec<Resource>,
    /// Parameters of the server's own. One that this crate sets is refused.
    pub extra: Vec<(String, String)>,
}

impl fmt::Debug for SignIn {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SignIn")
            .field("client", &self.client)
            .finish_non_exhaustive()
    }
}

impl SignIn {
    /// Begins one sign-in. Each needs [`Entropy`] of its own.
    pub fn start(self, server: &Server, entropy: Entropy) -> Result<Pending> {
        validate_redirect(&self.redirect)?;
        let mut keys: HashSet<_> = server
            .authorize
            .query_pairs()
            .map(|(key, _)| key.into_owned())
            .collect();
        for (key, _) in &self.extra {
            if crate::server::RESERVED.contains(&key.as_str()) || !keys.insert(key.clone()) {
                return Err(Error::Parameter);
            }
        }
        let verifier = URL_SAFE_NO_PAD.encode(entropy.verifier);
        let state = URL_SAFE_NO_PAD.encode(entropy.state);
        let challenge = URL_SAFE_NO_PAD.encode(Sha256::digest(verifier.as_bytes()));
        let mut url = server.authorize.clone();
        let mut query = url.query_pairs_mut();
        query.extend_pairs([
            ("client_id", self.client.id()),
            ("redirect_uri", self.redirect.as_str()),
            ("response_type", "code"),
            ("scope", &self.scopes.join(" ")),
            ("state", &state),
            ("code_challenge", &challenge),
            ("code_challenge_method", "S256"),
        ]);
        query.extend_pairs(self.login_hint.iter().map(|hint| ("login_hint", hint)));
        query.extend_pairs(self.resources.iter().map(|one| ("resource", one)));
        query.extend_pairs(&self.extra);
        drop(query);
        Ok(Pending {
            url,
            server: server.clone(),
            client: self.client,
            redirect: self.redirect,
            resources: self.resources,
            verifier: verifier.into(),
            state: state.into(),
        })
    }
}

/// A sign-in the user has not finished. Drop it to give up.
pub struct Pending {
    url: Url,
    server: Server,
    client: Client,
    redirect: Url,
    resources: Vec<Resource>,
    verifier: SecretString,
    state: SecretString,
}

impl fmt::Debug for Pending {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        // Not the URL, which has the state.
        f.debug_struct("Pending")
            .field("client", &self.client)
            .field("redirect", &self.redirect.as_str())
            .finish_non_exhaustive()
    }
}

/// The server's answer, brought by the user's browser.
#[derive(Clone, Debug)]
pub enum Callback {
    /// To exchange for tokens, at once and once.
    Code(Code),
    /// There will be none.
    Refused(Refusal),
}

/// Proof that the user agreed.
#[derive(Clone, Debug)]
pub struct Code(SecretString);

impl Pending {
    /// The page to open in the user's own browser.
    pub fn url(&self) -> &Url {
        &self.url
    }

    /// Reads the target of a request to the loopback address, such as
    /// `/?code=…&state=…`. `None` when it is not the answer to this sign-in,
    /// which any page or program can send: refuse it, and go on waiting.
    pub fn callback(&self, target: &str) -> Option<Callback> {
        if target.len() > crate::MAX_TARGET_BYTES
            || target.contains('#')
            || target.chars().any(char::is_control)
        {
            return None;
        }
        // Compare the raw origin-form path before a URL parser can fold dot segments.
        let (path, query) = target.split_once('?')?;
        if path != self.redirect.path() {
            return None;
        }
        let mut given = HashMap::new();
        for (key, value) in url::form_urlencoded::parse(query.as_bytes()) {
            // Two of one kind could be read differently elsewhere.
            if given.insert(key, value).is_some() {
                return None;
            }
        }
        if !same(given.get("state")?, self.state.expose_secret())
            || !self
                .server
                .issuer
                .accepts(given.get("iss").map(|iss| &**iss))
        {
            return None;
        }
        match (given.get("code"), given.get("error")) {
            (Some(code), None) if !code.is_empty() => {
                Some(Callback::Code(Code(code.to_string().into())))
            },
            (None, Some(error)) => Some(Callback::Refused(Refusal::from(&**error))),
            _ => None,
        }
    }

    /// Exchanges the code for all resources requested at sign-in.
    /// For a single audience, use [`Self::exchange_for`]. Read the reply with
    /// [`Tokens::decode`](crate::Tokens::decode).
    pub fn exchange(&self, code: &Code) -> Form {
        self.exchange_form(code).with_resources(&self.resources)
    }

    /// Selects resources for the access token (RFC 8707). If sign-in named
    /// resources, only those may be selected. An empty slice omits the field
    /// and lets the server choose its default.
    pub fn exchange_for(&self, code: &Code, resources: &[Resource]) -> Result<Form> {
        if !self.resources.is_empty()
            && resources
                .iter()
                .any(|resource| !self.resources.contains(resource))
        {
            return Err(Error::Resource);
        }
        Ok(self.exchange_form(code).with_resources(resources))
    }

    fn exchange_form(&self, code: &Code) -> Form {
        Form::new(&self.server.token, &self.client, [
            ("grant_type", "authorization_code".into()),
            ("redirect_uri", self.redirect.as_str().into()),
            ("code", code.0.clone()),
            ("code_verifier", self.verifier.clone()),
        ])
    }
}

/// Compares without telling, by the time it takes, how much was right.
fn same(given: &str, expected: &str) -> bool {
    given.len() == expected.len()
        && given
            .bytes()
            .zip(expected.bytes())
            .fold(0, |wrong, (a, b)| wrong | (a ^ b))
            == 0
}
