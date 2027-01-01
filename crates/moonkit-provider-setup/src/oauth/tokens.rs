use {
    base64::{
        Engine,
        engine::general_purpose::{STANDARD, URL_SAFE_NO_PAD},
    },
    secrecy08::{ExposeSecret, Secret},
    serde::{Deserialize, Serialize, Serializer},
    url::Url,
};

use {
    super::{Kind, OAuthClient},
    crate::{Error, Result},
};

#[derive(Deserialize)]
pub(super) struct TokenResponse {
    pub access_token: Option<Secret<String>>,
    pub refresh_token: Option<Secret<String>>,
    pub id_token: Option<Secret<String>>,
    pub account_id: Option<String>,
    pub expires_in: Option<u64>,
    pub error: Option<String>,
}

/// A credential for a single trusted OAuth registration. Only encode it for
/// storage in the host's secret store, never in preferences or a snapshot.
pub struct OAuthTokens(Stored);

#[derive(Serialize, Deserialize)]
struct Stored {
    provider: Kind,
    token_url: String,
    client_id: String,
    #[serde(serialize_with = "serialize_secret")]
    access_token: Secret<String>,
    #[serde(serialize_with = "serialize_optional")]
    refresh_token: Option<Secret<String>>,
    #[serde(serialize_with = "serialize_optional")]
    id_token: Option<Secret<String>>,
    account_id: Option<String>,
    expires_at: Option<u64>,
    api_base_url: Option<String>,
}

fn serialize_secret<S: Serializer>(
    secret: &Secret<String>,
    serializer: S,
) -> Result<S::Ok, S::Error> {
    serializer.serialize_str(secret.expose_secret())
}

fn serialize_optional<S: Serializer>(
    secret: &Option<Secret<String>>,
    serializer: S,
) -> Result<S::Ok, S::Error> {
    secret
        .as_ref()
        .map(ExposeSecret::expose_secret)
        .serialize(serializer)
}

impl OAuthTokens {
    pub fn access_token(&self) -> &str {
        self.0.access_token.expose_secret()
    }

    pub fn account_id(&self) -> Option<&str> {
        self.0.account_id.as_deref()
    }

    /// Unix seconds, if provided by the issuer.
    pub fn expires_at(&self) -> Option<u64> {
        self.0.expires_at
    }

    /// Copilot endpoint after validating the issuer's metadata.
    pub fn api_base_url(&self) -> Option<&str> {
        self.0.api_base_url.as_deref()
    }

    pub(super) fn refresh_token(&self) -> Option<&Secret<String>> {
        self.0.refresh_token.as_ref()
    }

    pub fn encode_secret(&self) -> Result<String> {
        serde_json::to_string(&self.0).map_err(|_| Error::InvalidResponse)
    }

    pub fn decode_secret(input: &str) -> Result<Self> {
        let stored: Stored = serde_json::from_str(input).map_err(|_| Error::LoginRequired)?;
        let tokens = Self::checked(stored).map_err(|_| Error::LoginRequired)?;
        let stored = &tokens.0;
        match (stored.provider, stored.api_base_url.as_deref()) {
            (Kind::Copilot, Some(url)) if copilot_api(url).is_some() => {},
            (Kind::KimiCode | Kind::Codex, None) => {},
            _ => return Err(Error::WrongDestination),
        }
        Ok(tokens)
    }

    fn checked(stored: Stored) -> Result<Self> {
        if !usable(&stored.access_token)
            || stored
                .refresh_token
                .as_ref()
                .is_some_and(|token| !usable(token))
        {
            return Err(Error::InvalidResponse);
        }
        Ok(Self(stored))
    }

    /// Parse a host-approved Codex CLI auth.json import. Never opens files.
    pub fn import_codex(input: &str) -> Result<Self> {
        #[derive(Deserialize)]
        struct Export {
            tokens: TokenResponse,
        }
        let export: Export = serde_json::from_str(input).map_err(|_| Error::LoginRequired)?;
        let config = Kind::Codex.defaults();
        let response = export.tokens;
        let account_id = account_id(&response);
        let access = response.access_token.ok_or(Error::InvalidResponse)?;
        let expires_at = claims(access.expose_secret()).and_then(|v| v.exp);
        Self::checked(Stored {
            provider: Kind::Codex,
            token_url: config.token_url,
            client_id: config.client_id,
            account_id,
            access_token: access,
            refresh_token: response.refresh_token,
            id_token: response.id_token,
            expires_at,
            api_base_url: None,
        })
    }
}

pub(super) fn usable(secret: &Secret<String>) -> bool {
    let raw = secret.expose_secret();
    !raw.is_empty() && raw.bytes().all(|b| b.is_ascii_graphic())
}

impl OAuthClient {
    /// Check registration binding even when the access token is still fresh.
    pub fn check_binding(&self, tokens: &OAuthTokens) -> Result<()> {
        let stored = &tokens.0;
        if self.kind != stored.provider
            || self.config.token_url != stored.token_url
            || self.config.client_id != stored.client_id
        {
            return Err(Error::WrongDestination);
        }
        Ok(())
    }

    pub(super) fn issue(
        &self,
        response: TokenResponse,
        old: Option<&OAuthTokens>,
    ) -> Result<OAuthTokens> {
        let previous_account = old.and_then(OAuthTokens::account_id);
        let account_id = account_id(&response);
        if previous_account
            .zip(account_id.as_deref())
            .is_some_and(|(old, new)| old != new)
        {
            return Err(Error::WrongDestination);
        }
        let account_id = account_id.or_else(|| previous_account.map(str::to_owned));
        let access = response.access_token.ok_or(Error::InvalidResponse)?;
        let now = (self.now)();
        let expires_at = response
            .expires_in
            .map(|secs| now.saturating_add(secs))
            .or_else(|| claims(access.expose_secret()).and_then(|v| v.exp));
        if expires_at.is_some_and(|exp| exp <= now) {
            return Err(Error::Expired);
        }
        let refresh = response
            .refresh_token
            .or_else(|| old.and_then(|s| s.0.refresh_token.clone()));
        OAuthTokens::checked(Stored {
            provider: self.kind,
            token_url: self.config.token_url.clone(),
            client_id: self.config.client_id.clone(),
            access_token: access,
            refresh_token: refresh,
            id_token: response
                .id_token
                .or_else(|| old.and_then(|s| s.0.id_token.clone())),
            account_id,
            expires_at,
            api_base_url: None,
        })
    }

    pub(super) async fn exchange_copilot(&self, github: &Secret<String>) -> Result<OAuthTokens> {
        #[derive(Deserialize)]
        struct Endpoints {
            api: Option<String>,
        }
        #[derive(Deserialize)]
        struct Reply {
            token: Secret<String>,
            expires_at: u64,
            endpoints: Option<Endpoints>,
            #[serde(rename = "proxy-ep")]
            proxy_ep: Option<String>,
        }
        let request = self
            .http
            .get(&self.copilot_url)
            .header("Authorization", format!("token {}", github.expose_secret()))
            .header("Accept", "application/json")
            .header(
                "User-Agent",
                "moltis/0.1.0 (GitHub Copilot compatible client)",
            );
        let (status, reply): (_, Reply) = super::response(request).await?;
        super::check_status(status)?;
        if reply.expires_at <= (self.now)() {
            return Err(Error::Expired);
        }
        // Only a missing legacy field permits the historical default.
        // Never reinterpret malformed issuer metadata as another audience.
        let endpoint = match (reply.endpoints.and_then(|e| e.api), reply.proxy_ep) {
            (Some(api), _) => copilot_api(&api).ok_or(Error::WrongDestination)?,
            (None, Some(proxy)) => {
                if !proxy
                    .bytes()
                    .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'.' | b'-'))
                {
                    return Err(Error::WrongDestination);
                }
                copilot_api(&format!("https://{proxy}")).ok_or(Error::WrongDestination)?
            },
            (None, None) => "https://api.individual.githubcopilot.com".into(),
        };
        OAuthTokens::checked(Stored {
            provider: Kind::Copilot,
            token_url: self.config.token_url.clone(),
            client_id: self.config.client_id.clone(),
            access_token: reply.token,
            // This long-lived GitHub token stays private to the exchange.
            refresh_token: Some(github.clone()),
            id_token: None,
            account_id: None,
            expires_at: Some(reply.expires_at),
            api_base_url: Some(endpoint),
        })
    }
}

fn copilot_api(input: &str) -> Option<String> {
    let url = Url::parse(input).ok()?;
    let host = url.host_str()?;
    if url.scheme() != "https"
        || !url.username().is_empty()
        || url.password().is_some()
        || url.port().is_some()
        || url.path() != "/"
        || url.query().is_some()
        || url.fragment().is_some()
        || !(host == "githubcopilot.com" || host.ends_with(".githubcopilot.com"))
    {
        return None;
    }
    Some(format!("https://{host}"))
}

#[derive(Deserialize)]
struct Claims {
    exp: Option<u64>,
    chatgpt_account_id: Option<String>,
    #[serde(rename = "https://api.openai.com/auth")]
    auth: Option<Auth>,
    organizations: Option<Vec<Organization>>,
}

#[derive(Deserialize)]
struct Auth {
    chatgpt_account_id: Option<String>,
}
#[derive(Deserialize)]
struct Organization {
    id: Option<String>,
}

// Unverified claims provide API routing metadata only, never authorization.
fn claims(token: &str) -> Option<Claims> {
    let part = token.split('.').nth(1)?;
    let bytes = URL_SAFE_NO_PAD
        .decode(part.trim_end_matches('='))
        .or_else(|_| STANDARD.decode(part))
        .ok()?;
    serde_json::from_slice(&bytes).ok()
}

fn account_id(response: &TokenResponse) -> Option<String> {
    response.account_id.clone().or_else(|| {
        [response.id_token.as_ref(), response.access_token.as_ref()]
            .into_iter()
            .flatten()
            .find_map(|token| {
                let info = claims(token.expose_secret())?;
                info.chatgpt_account_id
                    .or_else(|| info.auth?.chatgpt_account_id)
                    .or_else(|| info.organizations?.into_iter().next()?.id)
            })
    })
}
