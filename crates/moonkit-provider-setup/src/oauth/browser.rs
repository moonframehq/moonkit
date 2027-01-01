use std::{
    net::{IpAddr, Ipv4Addr, SocketAddr},
    time::Duration,
};

use {
    base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD},
    secrecy08::{ExposeSecret, Secret},
    sha2::{Digest, Sha256},
    tokio::{
        io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader},
        net::{TcpListener, TcpStream},
        time::{Instant, timeout, timeout_at},
    },
    url::{Host, Url, form_urlencoded},
};

use {
    super::{Kind, LoginPrompt, OAuthClient, OAuthTokens, interruptible},
    crate::{CancellationToken, Error, Result},
};

const BROWSER_TTL: Duration = Duration::from_secs(600);

/// A short-lived authorization request. Consumed on paste-back so neither
/// the code nor the verifier can be reused in another exchange.
pub struct BrowserLogin<'a> {
    client: &'a OAuthClient,
    verifier: Secret<String>,
    state: String,
    url: String,
    deadline: Instant,
}

impl OAuthClient {
    /// Begin manual paste-back, without binding a listener.
    pub fn begin_browser(&self) -> Result<BrowserLogin<'_>> {
        if self.kind != Kind::Codex {
            return Err(Error::OAuthConfig);
        }
        let verifier = URL_SAFE_NO_PAD.encode(rand::random::<[u8; 32]>());
        let challenge = URL_SAFE_NO_PAD.encode(Sha256::digest(verifier.as_bytes()));
        let state = URL_SAFE_NO_PAD.encode(rand::random::<[u8; 16]>());
        let mut url = Url::parse(&self.config.auth_url).map_err(|_| Error::OAuthConfig)?;
        url.query_pairs_mut()
            .append_pair("response_type", "code")
            .append_pair("client_id", &self.config.client_id)
            .append_pair("redirect_uri", &self.config.redirect_uri)
            .append_pair("code_challenge", &challenge)
            .append_pair("code_challenge_method", "S256")
            .append_pair("state", &state)
            .append_pair("scope", &self.config.scopes.join(" "))
            .append_pair("id_token_add_organizations", "true")
            .append_pair("codex_cli_simplified_flow", "true")
            .append_pair("originator", "pi");
        Ok(BrowserLogin {
            client: self,
            verifier: Secret::new(verifier),
            state,
            url: url.into(),
            deadline: Instant::now() + BROWSER_TTL,
        })
    }

    pub(super) async fn loopback_login(
        &self,
        prompt: impl FnOnce(LoginPrompt),
    ) -> Result<OAuthTokens> {
        let redirect = Url::parse(&self.config.redirect_uri).map_err(|_| Error::OAuthConfig)?;
        let addr = match redirect.host() {
            Some(Host::Domain("localhost")) => IpAddr::V4(Ipv4Addr::LOCALHOST),
            Some(Host::Ipv4(ip)) if ip.is_loopback() => IpAddr::V4(ip),
            Some(Host::Ipv6(ip)) if ip.is_loopback() => IpAddr::V6(ip),
            _ => return Err(Error::OAuthConfig),
        };
        let listener = TcpListener::bind(SocketAddr::new(
            addr,
            redirect.port().ok_or(Error::OAuthConfig)?,
        ))
        .await?;
        let pending = self.begin_browser()?;
        prompt(pending.prompt());
        let code = timeout_at(pending.deadline, async {
            loop {
                let (socket, _) = listener.accept().await?;
                // Ignore stray connections and favicon requests.
                match timeout(Duration::from_secs(3), pending.receive(socket, &redirect)).await {
                    Ok(Ok(code)) => return Ok(code),
                    Ok(Err(Error::AccessDenied)) => return Err(Error::AccessDenied),
                    _ => continue,
                }
            }
        })
        .await
        .map_err(|_| Error::Expired)??;
        drop(listener);
        pending.exchange(&code).await
    }
}

impl BrowserLogin<'_> {
    #[must_use]
    pub fn prompt(&self) -> LoginPrompt {
        LoginPrompt {
            url: self.url.clone(),
            code: None,
            expires_in: self
                .deadline
                .saturating_duration_since(Instant::now())
                .as_secs(),
        }
    }

    /// Accept the configured callback URL, a query string, or code#state.
    pub async fn finish(self, input: &str, cancel: &CancellationToken) -> Result<OAuthTokens> {
        interruptible(cancel, async {
            if Instant::now() >= self.deadline {
                return Err(Error::Expired);
            }
            let code = self.parse(input)?;
            self.exchange(&code).await
        })
        .await
    }

    fn parse(&self, input: &str) -> Result<String> {
        let input = input.trim();
        if input.len() > 64 * 1024 || input.contains(char::is_control) {
            return Err(Error::InvalidCallback);
        }
        // Raw callback parameters can themselves contain a URL (e.g. iss).
        // A scheme before the first field must be a valid, exact redirect.
        if input
            .split_once(':')
            .is_some_and(|(prefix, _)| !prefix.contains('='))
        {
            let mut url = Url::parse(input).map_err(|_| Error::InvalidCallback)?;
            // Never discard an alternate state, code or denial in another part
            // of the pasted callback.
            let query = url
                .query()
                .xor(url.fragment())
                .ok_or(Error::InvalidCallback)?
                .to_owned();
            url.set_query(None);
            url.set_fragment(None);
            if url.as_str() != self.client.config.redirect_uri {
                return Err(Error::InvalidCallback);
            }
            return self.query(&query);
        }
        if let Some(query) = input.strip_prefix('#') {
            return self.query(query);
        }
        if let Some((code, state)) = input.split_once('#') {
            if state.trim() != self.state || code.trim().is_empty() || code.contains(['?', '&']) {
                return Err(Error::InvalidCallback);
            }
            return Ok(code.trim().into());
        }
        self.query(input.trim_start_matches('?'))
    }

    fn query(&self, query: &str) -> Result<String> {
        if query.contains('#') {
            return Err(Error::InvalidCallback);
        }
        let mut state = None;
        let mut code = None;
        let mut denied = false;
        for (name, value) in form_urlencoded::parse(query.as_bytes()) {
            match name.as_ref() {
                "code" if code.is_none() => code = Some(value.into_owned()),
                "state" if state.is_none() => state = Some(value),
                "error" => denied = true,
                "code" | "state" => return Err(Error::InvalidCallback),
                _ => {},
            }
        }
        if state.as_deref() != Some(self.state.as_str()) {
            return Err(Error::InvalidCallback);
        }
        if denied {
            return Err(Error::AccessDenied);
        }
        code.filter(|value| !value.trim().is_empty() && !value.contains(char::is_control))
            .ok_or(Error::InvalidCallback)
    }

    async fn receive(&self, socket: TcpStream, redirect: &Url) -> Result<String> {
        let mut reader = BufReader::new(socket.take(16 * 1024));
        let mut line = String::new();
        reader.read_line(&mut line).await?;
        let mut result = line
            .trim_end()
            .strip_prefix("GET ")
            .and_then(|s| {
                s.strip_suffix(" HTTP/1.1")
                    .or_else(|| s.strip_suffix(" HTTP/1.0"))
            })
            .filter(|target| !target.contains([' ', '#']) && !target.contains(char::is_control))
            .and_then(|target| target.split_once('?'))
            .filter(|(path, _)| *path == redirect.path())
            .ok_or(Error::InvalidCallback)
            .and_then(|(_, query)| self.query(query));
        let mut has_host = false;
        loop {
            line.clear();
            if reader.read_line(&mut line).await? == 0 {
                return Err(Error::InvalidCallback);
            }
            if line == "\r\n" || line == "\n" {
                break;
            }
            if let Some((name, value)) = line.split_once(':')
                && name.trim().eq_ignore_ascii_case("host")
            {
                if has_host || !value.trim().eq_ignore_ascii_case(redirect.authority()) {
                    result = Err(Error::InvalidCallback);
                }
                has_host = true;
            }
        }
        if !has_host {
            result = Err(Error::InvalidCallback);
        }
        let (status, body) = if result.is_ok() {
            (
                "200 OK",
                "Code received. Return to the app to finish signing in.",
            )
        } else if matches!(result, Err(Error::AccessDenied)) {
            (
                "200 OK",
                "Authorization declined. You can close this window.",
            )
        } else {
            ("400 Bad Request", "Invalid callback.")
        };
        let response = format!(
            "HTTP/1.1 {status}\r\nContent-Type: text/plain\r\nCache-Control: no-store\r\nReferrer-Policy: no-referrer\r\nConnection: close\r\n\r\n{body}"
        );
        let _ = reader
            .into_inner()
            .into_inner()
            .write_all(response.as_bytes())
            .await;
        result
    }

    async fn exchange(self, code: &str) -> Result<OAuthTokens> {
        let token = self
            .client
            .token(&[
                ("grant_type", "authorization_code"),
                ("code", code),
                ("redirect_uri", &self.client.config.redirect_uri),
                ("code_verifier", self.verifier.expose_secret()),
            ])
            .await?;
        self.client.issue(token, None)
    }
}
