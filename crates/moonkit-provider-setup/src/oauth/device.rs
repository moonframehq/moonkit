use std::time::Duration;

use {
    secrecy::{ExposeSecret, Secret},
    serde::Deserialize,
    tokio::time::{Instant, sleep, timeout_at},
    url::Url,
};

use {
    super::{Kind, LoginPrompt, OAuthClient, OAuthTokens, TokenResponse, check_status, response},
    crate::{Error, Result},
};

#[derive(Deserialize)]
struct DeviceCode {
    device_code: Secret<String>,
    user_code: String,
    verification_uri: String,
    verification_uri_complete: Option<String>,
    interval: Option<u64>,
    expires_in: Option<u64>,
}

impl OAuthClient {
    pub(super) async fn device_login(
        &self,
        prompt: impl FnOnce(LoginPrompt),
    ) -> Result<OAuthTokens> {
        let scopes = self.config.scopes.join(" ");
        let (status, code): (_, DeviceCode) =
            response(self.post(&self.config.auth_url, &[("scope", &scopes)])).await?;
        check_status(status)?;
        let expires_in = code.expires_in.unwrap_or(900).min(900);
        if expires_in == 0 {
            return Err(Error::Expired);
        }
        let deadline = Instant::now() + Duration::from_secs(expires_in);
        let url = verification_url(self, &code)?;
        prompt(LoginPrompt {
            url,
            code: Some(code.user_code),
            expires_in,
        });
        let mut interval = code.interval.unwrap_or(5).clamp(1, 900);
        let token = timeout_at(deadline, async {
            loop {
                sleep(Duration::from_secs(interval)).await;
                // A timeout polls its inner future first. At the boundary,
                // never send the device secret or accept a late response.
                if Instant::now() >= deadline {
                    return Err(Error::Expired);
                }
                let form = [
                    ("device_code", code.device_code.expose_secret().as_str()),
                    ("grant_type", "urn:ietf:params:oauth:grant-type:device_code"),
                ];
                let (status, token): (_, TokenResponse) =
                    response(self.post(&self.config.token_url, &form)).await?;
                if Instant::now() >= deadline {
                    return Err(Error::Expired);
                }
                match token.error.as_deref() {
                    Some("authorization_pending") => continue,
                    Some("slow_down") => {
                        interval += 5;
                        continue;
                    },
                    Some("access_denied") => return Err(Error::AccessDenied),
                    Some("expired_token") => return Err(Error::Expired),
                    Some(_) => return Err(Error::InvalidResponse),
                    None => {
                        check_status(status)?;
                        return Ok(token);
                    },
                }
            }
        })
        .await
        .map_err(|_| Error::Expired)??;
        if self.kind == Kind::Copilot {
            let github = token
                .access_token
                .filter(super::tokens::usable)
                .ok_or(Error::InvalidResponse)?;
            return self.exchange_copilot(&github).await;
        }
        self.issue(token, None)
    }
}

fn verification_url(client: &OAuthClient, code: &DeviceCode) -> Result<String> {
    let private = code.device_code.expose_secret();
    if !super::tokens::usable(&code.device_code)
        || code.user_code.trim().is_empty()
        || code.user_code.len() > 1024
        || code.user_code.contains(char::is_control)
        || code.user_code == *private
    {
        return Err(Error::InvalidResponse);
    }
    let kind = client.kind;
    let complete = code
        .verification_uri_complete
        .as_deref()
        .filter(|s| !s.trim().is_empty());
    let base = Url::parse(&code.verification_uri).map_err(|_| Error::InvalidResponse)?;
    let mut url = Url::parse(complete.unwrap_or(&code.verification_uri))
        .map_err(|_| Error::InvalidResponse)?;
    if !base.username().is_empty()
        || base.password().is_some()
        || url.scheme() != "https"
        || !url.username().is_empty()
        || url.password().is_some()
        || url.origin() != base.origin()
    {
        return Err(Error::InvalidResponse);
    }
    // Built-in sign-ins must lead to the same pages the desktop and SSH
    // clients allow. A custom registration has its own trusted issuer.
    if client.config.auth_url == kind.defaults().auth_url && !trusted_page(kind, &url) {
        return Err(Error::InvalidResponse);
    }
    if kind == Kind::KimiCode && complete.is_none() {
        url.query_pairs_mut()
            .append_pair("user_code", &code.user_code);
    }
    if url.as_str().len() > 8192
        || url.query_pairs().any(|(_, value)| value == *private)
        || url
            .path_segments()
            .is_some_and(|mut parts| parts.any(|part| part == private))
        || url.fragment() == Some(private)
    {
        return Err(Error::InvalidResponse);
    }
    Ok(url.into())
}

fn trusted_page(kind: Kind, url: &Url) -> bool {
    if url.port().is_some() {
        return false;
    }
    match kind {
        Kind::Copilot => {
            url.host_str() == Some("github.com")
                && url.path() == "/login/device"
                && url.fragment().is_none()
        },
        Kind::KimiCode => matches!(
            url.host_str(),
            Some("auth.kimi.com" | "www.kimi.com" | "kimi.com")
        ),
        Kind::Codex => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn built_in_device_pages_match_local_and_remote_settings_clients() -> Result<()> {
        let github = OAuthClient::new("github-copilot", None)?;
        let kimi = OAuthClient::new("kimi-code", Some("fixture"))?;
        let mut code = DeviceCode {
            device_code: Secret::new("private-grant".into()),
            user_code: "TEST-1234".into(),
            verification_uri: "https://github.com/login/device".into(),
            verification_uri_complete: None,
            interval: None,
            expires_in: None,
        };
        assert_eq!(verification_url(&github, &code)?, code.verification_uri);
        assert!(verification_url(&kimi, &code).is_err());
        for bad in [
            "https://github.com/login/device?user_code=private%2Dgrant",
            "https://github.com/login/device#private-grant",
            "https://github.com/logout",
            "https://github.com:9443/login/device",
            "https://github.com.untrusted.invalid/login/device",
            "https://user@github.com/login/device",
        ] {
            code.verification_uri = bad.into();
            assert!(verification_url(&github, &code).is_err());
        }
        for host in ["kimi.com", "www.kimi.com", "auth.kimi.com"] {
            code.verification_uri = format!("https://{host}/device");
            assert_eq!(
                verification_url(&kimi, &code)?,
                format!("https://{host}/device?user_code=TEST-1234")
            );
        }
        code.verification_uri_complete = Some("https://untrusted.invalid/start".into());
        assert!(verification_url(&kimi, &code).is_err());
        code.verification_uri_complete = None;
        for bad in ["private-grant", "code\nnext"] {
            code.user_code = bad.into();
            assert!(verification_url(&kimi, &code).is_err());
        }
        Ok(())
    }
}
