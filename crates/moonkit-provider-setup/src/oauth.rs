//! Codex authorization code + PKCE, GitHub Copilot and Kimi device login.
//! No environment, filesystem, browser launch or account store access here.

use std::time::{Duration, SystemTime, UNIX_EPOCH};

use {
    moonkit_llm::OAuthProviderConfig,
    reqwest::{Client, ClientBuilder, RequestBuilder, StatusCode, redirect::Policy},
    secrecy08::ExposeSecret,
    serde::{Deserialize, Serialize, de::DeserializeOwned},
    tokio::time::timeout,
    url::Url,
};

use crate::{CancellationToken, Error, Result, normalize_base_url, url_policy::loopback};

// keep-sorted start
mod browser;
mod device;
mod tokens;
// keep-sorted end

use tokens::TokenResponse;
pub use {browser::BrowserLogin, tokens::OAuthTokens};

const COPILOT_TOKEN_URL: &str = "https://api.github.com/copilot_internal/v2/token";

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
enum Kind {
    #[serde(rename = "openai-codex")]
    Codex,
    #[serde(rename = "github-copilot")]
    Copilot,
    KimiCode,
}

impl Kind {
    fn parse(name: &str) -> Result<Self> {
        match name {
            "openai-codex" => Ok(Self::Codex),
            "github-copilot" => Ok(Self::Copilot),
            "kimi-code" => Ok(Self::KimiCode),
            _ => Err(Error::OAuthConfig),
        }
    }

    fn defaults(self) -> OAuthProviderConfig {
        let (client, auth, token) = match self {
            Self::Copilot => (
                "Iv1.b507a08c87ecfe98",
                "https://github.com/login/device/code",
                "https://github.com/login/oauth/access_token",
            ),
            Self::KimiCode => (
                "17e5f671-d194-4dfb-9706-5516cb48c098",
                "https://auth.kimi.com/api/oauth/device_authorization",
                "https://auth.kimi.com/api/oauth/token",
            ),
            Self::Codex => {
                return OAuthProviderConfig {
                    client_id: "app_EMoamEEZ73f0CkXaXp7hrann".into(),
                    auth_url: "https://auth.openai.com/oauth/authorize".into(),
                    token_url: "https://auth.openai.com/oauth/token".into(),
                    redirect_uri: "http://localhost:1455/auth/callback".into(),
                    scopes: ["openid", "profile", "email", "offline_access"]
                        .map(String::from)
                        .into(),
                    callback_port: 1455,
                };
            },
        };
        OAuthProviderConfig {
            client_id: client.into(),
            auth_url: auth.into(),
            token_url: token.into(),
            redirect_uri: String::new(),
            scopes: Vec::new(),
            callback_port: 0,
        }
    }
}

/// Pass only to an authorized, private login UI. The URL may contain a code.
pub struct LoginPrompt {
    pub url: String,
    pub code: Option<String>,
    pub expires_in: u64,
}

/// One trusted provider configuration. Build one per host profile.
pub struct OAuthClient {
    kind: Kind,
    config: OAuthProviderConfig,
    http: Client,
    device_id: Option<String>,
    copilot_url: String,
    now: fn() -> u64,
}

impl OAuthClient {
    /// Built-ins use public client registrations from Moltis. For Kimi, supply
    /// a stable, host-generated per-profile device identifier.
    pub fn new(kind: &str, device_id: Option<&str>) -> Result<Self> {
        Self::with_config(
            kind,
            device_id,
            Self::defaults(kind)?,
            Client::builder().no_proxy(),
        )
    }

    pub fn defaults(kind: &str) -> Result<OAuthProviderConfig> {
        Ok(Kind::parse(kind)?.defaults())
    }

    /// Override only from trusted host settings. Redirects are always disabled.
    pub fn with_config(
        kind: &str,
        device_id: Option<&str>,
        mut config: OAuthProviderConfig,
        builder: ClientBuilder,
    ) -> Result<Self> {
        let kind = Kind::parse(kind)?;
        if config.client_id.trim().is_empty() {
            return Err(Error::OAuthConfig);
        }
        normalize_base_url(&config.auth_url)?;
        normalize_base_url(&config.token_url)?;
        if kind == Kind::Codex {
            let mut redirect = Url::parse(&config.redirect_uri).map_err(|_| Error::OAuthConfig)?;
            normalize_base_url(&config.redirect_uri)?;
            if !loopback(&redirect) || redirect.port().is_none_or(|port| port == 0) {
                return Err(Error::OAuthConfig);
            }
            redirect
                .set_scheme("http")
                .map_err(|_| Error::OAuthConfig)?;
            config.redirect_uri = redirect.to_string();
        }
        if kind == Kind::KimiCode
            && device_id
                .is_none_or(|id| id.trim().is_empty() || !id.bytes().all(|c| c.is_ascii_graphic()))
        {
            return Err(Error::OAuthConfig);
        }
        let http = builder
            .redirect(Policy::none())
            .retry(reqwest::retry::never())
            .timeout(Duration::from_secs(30))
            .build()
            .map_err(network)?;
        Ok(Self {
            kind,
            config,
            http,
            device_id: device_id.map(str::to_owned),
            copilot_url: COPILOT_TOKEN_URL.into(),
            now: || {
                SystemTime::now()
                    .duration_since(UNIX_EPOCH)
                    .unwrap_or_default()
                    .as_secs()
            },
        })
    }

    /// Run the appropriate flow until completion, expiry, or cancellation.
    /// Browser callbacks bind a loopback listener before publishing the URL.
    pub async fn login(
        &self,
        cancel: &CancellationToken,
        prompt: impl FnOnce(LoginPrompt),
    ) -> Result<OAuthTokens> {
        self.login_with_wait(cancel, prompt, tokio::time::sleep)
            .await
    }

    async fn login_with_wait<F: Future<Output = ()>>(
        &self,
        cancel: &CancellationToken,
        prompt: impl FnOnce(LoginPrompt),
        wait: impl FnMut(Duration) -> F,
    ) -> Result<OAuthTokens> {
        interruptible(cancel, async {
            match self.kind {
                Kind::Codex => self.loopback_login(prompt).await,
                Kind::Copilot | Kind::KimiCode => self.device_login(prompt, wait).await,
            }
        })
        .await
    }

    /// Reload the current credentials under the host account lock, then call
    /// this method and atomically store any replacement before releasing it.
    pub async fn refresh_if_needed(
        &self,
        tokens: &OAuthTokens,
        cancel: &CancellationToken,
    ) -> Result<Option<OAuthTokens>> {
        if cancel.is_cancelled() {
            return Err(Error::Cancelled);
        }
        let threshold = match self.kind {
            Kind::Copilot => 60,
            Kind::Codex | Kind::KimiCode => 300,
        };
        self.check_binding(tokens)?;
        if tokens
            .expires_at()
            .is_none_or(|exp| exp > (self.now)().saturating_add(threshold))
        {
            return Ok(None);
        }
        self.refresh(tokens, cancel).await.map(Some)
    }

    /// Force a refresh within the original account and API origin. A new
    /// Copilot origin requires a fresh, explicitly reviewed sign-in.
    pub async fn refresh(
        &self,
        tokens: &OAuthTokens,
        cancel: &CancellationToken,
    ) -> Result<OAuthTokens> {
        self.check_binding(tokens)?;
        if cancel.is_cancelled() {
            return Err(Error::Cancelled);
        }
        let refresh = tokens.refresh_token().ok_or(Error::LoginRequired)?;
        interruptible(cancel, async {
            if self.kind == Kind::Copilot {
                let updated = self.exchange_copilot(refresh).await?;
                if updated.api_base_url() != tokens.api_base_url() {
                    return Err(Error::WrongDestination);
                }
                return Ok(updated);
            }
            let body = self
                .token(&[
                    ("grant_type", "refresh_token"),
                    ("refresh_token", refresh.expose_secret()),
                ])
                .await?;
            self.issue(body, Some(tokens))
        })
        .await
    }

    fn post(&self, url: &str, fields: &[(&str, &str)]) -> RequestBuilder {
        let mut form = fields.to_vec();
        form.push(("client_id", &self.config.client_id));
        let request = self
            .http
            .post(url)
            .header("Accept", "application/json")
            .form(&form);
        if self.kind != Kind::KimiCode {
            return request;
        }
        request
            .header("X-Msh-Platform", "web")
            .header("X-Msh-Version", "1.0.0")
            .header("X-Msh-Device-Name", "moltis")
            .header("X-Msh-Device-Model", "cli")
            .header("X-Msh-Os-Version", std::env::consts::OS)
            .header(
                "X-Msh-Device-Id",
                self.device_id.as_deref().unwrap_or_default(),
            )
    }

    async fn token(&self, fields: &[(&str, &str)]) -> Result<TokenResponse> {
        let (status, token): (_, TokenResponse) =
            response(self.post(&self.config.token_url, fields)).await?;
        if let Some(error) = token.error.as_deref() {
            return Err(match error {
                "access_denied" => Error::AccessDenied,
                "expired_token" => Error::Expired,
                "invalid_grant" => Error::LoginRequired,
                _ => Error::InvalidResponse,
            });
        }
        check_status(status)?;
        Ok(token)
    }
}

fn check_status(status: StatusCode) -> Result<()> {
    match status {
        StatusCode::UNAUTHORIZED => Err(Error::LoginRequired),
        StatusCode::FORBIDDEN => Err(Error::AccessDenied),
        status if status.is_success() => Ok(()),
        status => Err(Error::HttpStatus(status.as_u16())),
    }
}

fn network(error: reqwest::Error) -> Error {
    Error::Network(error.without_url())
}

// OAuth errors may be JSON on HTTP 400 (e.g. authorization_pending).
// Never propagate a remote body or a decoder error containing its fields.
async fn response<T: DeserializeOwned>(request: RequestBuilder) -> Result<(StatusCode, T)> {
    let mut reply = request.send().await.map_err(network)?;
    let status = reply.status();
    if status != StatusCode::BAD_REQUEST {
        check_status(status)?;
    }
    let mut bytes = Vec::new();
    while let Some(chunk) = reply.chunk().await.map_err(network)? {
        if bytes.len() + chunk.len() > 256 * 1024 {
            return Err(Error::InvalidResponse);
        }
        bytes.extend_from_slice(&chunk);
    }
    let body = serde_json::from_slice(&bytes).map_err(|_| Error::InvalidResponse)?;
    Ok((status, body))
}

async fn interruptible<T>(
    cancel: &CancellationToken,
    task: impl Future<Output = Result<T>>,
) -> Result<T> {
    tokio::select! {
        biased;
        () = cancel.cancelled() => Err(Error::Cancelled),
        result = timeout(Duration::from_secs(930), task) => result.map_err(|_| Error::Expired)?,
    }
}

#[cfg(test)]
mod tests;
