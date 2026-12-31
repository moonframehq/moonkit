use {
    crate::{
        Client, Error, Resource, Result, Server,
        server::{Issuer, https},
    },
    secrecy::SecretString,
    serde::{Deserialize, Serialize},
    std::fmt,
    url::Url,
};

/// What a server says of itself (RFC 8414), for one that is not built in.
#[derive(Clone)]
pub struct Discovery {
    server: Server,
    registration: Option<Url>,
    resources: Option<Vec<Resource>>,
}

impl fmt::Debug for Discovery {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Discovery")
            .field("server", &self.server)
            .finish_non_exhaustive()
    }
}

fn issuer_url(issuer: &str) -> Result<Url> {
    let url = https(issuer)?;
    if url.query().is_some() {
        return Err(Error::Address);
    }
    Ok(url)
}

impl Discovery {
    /// Where `issuer` keeps it. For one with a path, the well-known part comes
    /// before the path.
    pub fn url(issuer: &str) -> Result<Url> {
        let mut url = issuer_url(issuer)?;
        let path = url.path().trim_end_matches('/').to_owned();
        url.set_path(&format!("/.well-known/oauth-authorization-server{path}"));
        Ok(url)
    }

    /// Reads what was found at [`Self::url`]. It must be of the same `issuer`.
    pub fn decode(issuer: &str, status: u16, body: &[u8]) -> Result<Self> {
        #[derive(Deserialize)]
        struct Metadata {
            issuer: String,
            authorization_endpoint: String,
            token_endpoint: String,
            revocation_endpoint: Option<String>,
            registration_endpoint: Option<String>,
            protected_resources: Option<Vec<Resource>>,
        }
        issuer_url(issuer)?;
        let found: Metadata = crate::input::reply(status, body)?;
        if found.issuer != issuer {
            return Err(Error::Issuer);
        }
        let optional = |address: Option<String>| address.map(|one| https(&one)).transpose();
        Ok(Self {
            server: Server {
                authorize: https(&found.authorization_endpoint)?,
                token: https(&found.token_endpoint)?,
                revoke: optional(found.revocation_endpoint)?,
                // Metadata cannot opt the app out of its mix-up defense.
                issuer: Issuer::Always(found.issuer),
                rotates: true,
            },
            registration: optional(found.registration_endpoint)?,
            resources: found.protected_resources,
        })
    }

    /// Where to sign in. Discovered servers must return the exact issuer in
    /// each callback (RFC 9207), even if they omit the capability flag.
    /// Only use metadata retrieved from the intended issuer. Check endpoint
    /// origins against the app's network policy before making any requests.
    pub fn server(&self) -> &Server {
        &self.server
    }

    /// Where an app can register itself, if it can.
    pub fn registration(&self) -> Option<&Url> {
        self.registration.as_ref()
    }

    /// The services the server gives tokens for, when it lists them.
    pub fn resources(&self) -> Option<&[Resource]> {
        self.resources.as_deref()
    }

    /// Whether every address is of the issuer's own origin. Many servers have
    /// another, so an app checks this only for one it knows not to.
    pub fn is_one_origin(&self) -> bool {
        let origin = self.server.token.origin();
        [&self.server.authorize]
            .into_iter()
            .chain(&self.server.revoke)
            .chain(&self.registration)
            .all(|url| url.origin() == origin)
            && match &self.server.issuer {
                Issuer::Always(issuer) | Issuer::WhenGiven(issuer) => {
                    Url::parse(issuer).is_ok_and(|url| url.origin() == origin)
                },
                Issuer::MicrosoftTenant => false,
            }
    }
}

/// A public app that registers itself (RFC 7591), before each sign-in, as the
/// port in its callback changes.
#[derive(Clone)]
pub struct Registration<'a> {
    /// The name the user sees when asked.
    pub name: &'a str,
    /// The callback of the sign-in it is for.
    pub redirect: &'a Url,
    /// All it will ask for.
    pub scopes: &'a [&'a str],
}

impl fmt::Debug for Registration<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Registration").finish_non_exhaustive()
    }
}

impl Registration<'_> {
    /// The JSON to POST to [`Discovery::registration`].
    pub fn body(&self) -> Result<Vec<u8>> {
        #[derive(Serialize)]
        struct Body<'a> {
            client_name: &'a str,
            application_type: &'static str,
            redirect_uris: [&'a str; 1],
            grant_types: [&'static str; 2],
            response_types: [&'static str; 1],
            token_endpoint_auth_method: &'static str,
            scope: String,
        }
        crate::sign_in::validate_redirect(self.redirect)?;
        serde_json::to_vec(&Body {
            client_name: self.name,
            application_type: "native",
            redirect_uris: [self.redirect.as_str()],
            grant_types: ["authorization_code", "refresh_token"],
            response_types: ["code"],
            token_endpoint_auth_method: "none",
            scope: self.scopes.join(" "),
        })
        .map_err(|error| Error::Reply(error.into()))
    }

    /// Reads the reply: the app, as the server now knows it.
    /// Accepts public clients and explicit client_secret_post registrations.
    /// An omitted method defaults to HTTP Basic (RFC 7591), which forms cannot express.
    pub fn decode(status: u16, body: &[u8]) -> Result<Client> {
        // A unit enum also accepts {"client_secret_post":null}. Only a method
        // name in the wire format can authorize sending the client secret.
        #[derive(Deserialize, Default)]
        #[serde(field_identifier)]
        enum Method {
            #[serde(rename = "none")]
            Public,
            #[serde(rename = "client_secret_post")]
            Post,
            #[default]
            #[serde(other)]
            Unsupported,
        }
        #[derive(Deserialize)]
        struct Registered {
            client_id: String,
            client_secret: Option<SecretString>,
            #[serde(default)]
            token_endpoint_auth_method: Method,
        }
        let registered: Registered = crate::input::reply(status, body)?;
        match (
            registered.token_endpoint_auth_method,
            registered.client_secret,
        ) {
            (Method::Public, None) => Client::public(registered.client_id),
            (Method::Post, Some(secret)) => Client::with_secret(registered.client_id, secret),
            (Method::Public, Some(_)) | (Method::Post, None) => Err(Error::Client),
            (Method::Unsupported, _) => Err(Error::Authentication),
        }
    }
}
