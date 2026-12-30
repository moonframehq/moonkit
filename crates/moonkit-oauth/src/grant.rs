use {
    crate::{Client, Error, Form, Resource, Result, Server},
    moonkit_time::UnixMillis,
    secrecy::{ExposeSecret, SecretString},
    serde::Deserialize,
};

/// A token is renewed this long before it ends, so it outlives the request it
/// is sent with.
const MARGIN_MS: i64 = 90_000;
/// For how long a token holds when the server does not say.
const UNSAID_SECS: u64 = 3600;

// RFC 6750 bearer credentials have a non-empty alphabet followed only by
// optional padding. Refresh tokens are opaque visible ASCII (RFC 6749).
fn validate(access: &SecretString, refresh: Option<&SecretString>) -> Result<()> {
    let value = access.expose_secret().trim_end_matches('=');
    if value.is_empty()
        || !value
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"-._~+/".contains(&b))
    {
        return Err(Error::Token);
    }
    if let Some(token) = refresh {
        let value = token.expose_secret();
        if value.is_empty() || !value.bytes().all(|b| b.is_ascii_graphic()) {
            return Err(Error::Token);
        }
    }
    Ok(())
}

/// A token endpoint's reply.
#[derive(Clone, Debug)]
pub struct Tokens {
    access: SecretString,
    refresh: Option<SecretString>,
    expires_in: u64,
    scopes: Option<Vec<String>>,
}

impl Tokens {
    /// Reads a code exchange reply, including refusals. For refresh replies
    /// use [`Grant::refreshed`] so an uncertain rotation requires sign-in.
    pub fn decode(status: u16, body: &[u8]) -> Result<Self> {
        #[derive(Deserialize)]
        struct Reply {
            access_token: SecretString,
            #[serde(default, deserialize_with = "present_refresh")]
            refresh_token: Option<SecretString>,
            expires_in: Option<u64>,
            token_type: String,
            scope: Option<String>,
        }
        // Only an absent field means the current refresh token stays valid.
        fn present_refresh<'de, D: serde::Deserializer<'de>>(
            d: D,
        ) -> Result<Option<SecretString>, D::Error> {
            SecretString::deserialize(d).map(Some)
        }
        let reply: Reply = crate::input::reply(status, body)?;
        validate(&reply.access_token, reply.refresh_token.as_ref())?;
        if !reply.token_type.eq_ignore_ascii_case("bearer") || reply.expires_in == Some(0) {
            return Err(Error::Token);
        }
        Ok(Self {
            access: reply.access_token,
            refresh: reply.refresh_token,
            expires_in: reply.expires_in.unwrap_or(UNSAID_SECS),
            scopes: reply
                .scope
                .map(|scope| scope.split_whitespace().map(str::to_owned).collect()),
        })
    }

    /// What was granted, when the server says so. It must when that is not
    /// what was asked for.
    pub fn scopes(&self) -> Option<&[String]> {
        self.scopes.as_deref()
    }

    fn cover(&self, needed: &[&str]) -> Result<()> {
        let Some(scopes) = &self.scopes else {
            return Ok(());
        };
        if needed.iter().all(|one| scopes.iter().any(|has| has == one)) {
            return Ok(());
        }
        Err(Error::Scope)
    }

    fn ends(&self, now: UnixMillis) -> UnixMillis {
        let ms = i64::try_from(self.expires_in)
            .unwrap_or(i64::MAX)
            .saturating_mul(1000);
        UnixMillis(now.0.saturating_add(ms))
    }
}

/// Access the user gave, that lasts until they take it back.
#[derive(Clone, Debug)]
pub struct Grant {
    access: SecretString,
    refresh: SecretString,
    expires_at: UnixMillis,
}

impl Grant {
    /// A first sign-in's. `needed` are the scopes the app cannot do without;
    /// leave out those that ask for something else than access, as
    /// `offline_access` does, which servers do not repeat.
    pub fn new(tokens: Tokens, now: UnixMillis, needed: &[&str]) -> Result<Self> {
        tokens.cover(needed)?;
        let expires_at = tokens.ends(now);
        Ok(Self {
            refresh: tokens.refresh.ok_or(Error::NotLasting)?,
            access: tokens.access,
            expires_at,
        })
    }

    /// Restores saved credentials after checking both tokens.
    pub fn saved(
        access: SecretString,
        refresh: SecretString,
        expires_at: UnixMillis,
    ) -> Result<Self> {
        validate(&access, Some(&refresh))?;
        Ok(Self {
            access,
            refresh,
            expires_at,
        })
    }

    /// The token to send with a request, while [`Self::is_fresh`].
    pub fn access(&self) -> &SecretString {
        &self.access
    }

    /// The token that gets others. It goes to the sign-in server alone.
    pub fn refresh_token(&self) -> &SecretString {
        &self.refresh
    }

    /// When the access token ends.
    pub fn expires_at(&self) -> UnixMillis {
        self.expires_at
    }

    /// Whether the access token holds for long enough to be used.
    pub fn is_fresh(&self, now: UnixMillis) -> bool {
        self.expires_at.0 > now.0.saturating_add(MARGIN_MS)
    }

    /// Requests a new access token with optional scopes and no resource
    /// indicators. Use [`Self::refresh_for`] for a specific service.
    /// See the crate's documentation for what to save before sending it.
    pub fn refresh(&self, server: &Server, client: &Client, scopes: &[&str]) -> Form {
        self.refresh_for(server, client, scopes, &[])
    }

    /// Requests a new access token for the selected services (RFC 8707).
    /// The app keeps the granted resource identifiers alongside the grant
    /// and passes those it needs on each refresh.
    pub fn refresh_for(
        &self,
        server: &Server,
        client: &Client,
        scopes: &[&str],
        resources: &[Resource],
    ) -> Form {
        let mut pairs = vec![
            ("grant_type", "refresh_token".into()),
            ("refresh_token", self.refresh.clone()),
        ];
        if !scopes.is_empty() {
            pairs.push(("scope", scopes.join(" ").into()));
        }
        Form::new(&server.token, client, pairs).with_resources(resources)
    }

    /// Processes a refresh reply from the server used for [`Self::refresh`]
    /// or [`Self::refresh_for`]. A missing refresh token keeps the old one.
    /// After [`Error::RefreshUncertain`], never retry the old grant.
    pub fn refreshed(
        &self,
        server: &Server,
        status: u16,
        body: &[u8],
        now: UnixMillis,
        needed: &[&str],
    ) -> Result<Self> {
        let tokens = Tokens::decode(status, body).map_err(|error| {
            // An unreadable success or an unrecognized response may follow
            // consumption of a single-use token. Only a known refusal rules it out.
            if server.rotates()
                && ((200..300).contains(&status)
                    || matches!(error, Error::Refused {
                        refusal: crate::Refusal::Unknown,
                        ..
                    }))
            {
                return Error::RefreshUncertain(Box::new(error));
            }
            error
        })?;
        tokens.cover(needed)?;
        let expires_at = tokens.ends(now);
        Ok(Self {
            refresh: tokens.refresh.unwrap_or_else(|| self.refresh.clone()),
            access: tokens.access,
            expires_at,
        })
    }
}
