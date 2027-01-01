//! Credentials never leave the host. The resolver reloads OAuth grants
//! after acquiring the account lock so two chats cannot rotate one token.
use {
    crate::protocol::Event,
    moonkit_provider_setup::{CancellationToken, OAuthClient, OAuthTokens},
    moonkit_providers::{Endpoint, Transport},
    secrecy::{ExposeSecret, SecretString},
};

use super::{
    error::{Error, Result},
    settings::{Account, catalog},
    store::Host,
};

pub(super) struct Access {
    pub endpoint: Endpoint,
    pub key: Option<SecretString>,
}

impl Account {
    pub(super) fn client(&self) -> Result<OAuthClient> {
        let p = &self.provider;
        // OAuth tokens have fixed audiences. Never honor a caller-supplied
        // URL, even if it is a valid HTTPS endpoint.
        if p.kind != "github-copilot"
            && !catalog()
                .iter()
                .any(|x| x.kind == p.kind && x.endpoint == p.endpoint)
        {
            return Err(Error::Invalid);
        }
        #[cfg(test)]
        if let Ok(client) = login_tests::ISSUER.try_with(|issuer| issuer.client(p)) {
            return client;
        }
        Ok(OAuthClient::new(&p.kind, Some(&p.id))?)
    }

    pub(super) async fn login(
        &mut self,
        cancel: &CancellationToken,
        emit: &impl Fn(Event) -> Result<()>,
        callback: Option<super::Callback>,
        check_revision: impl FnOnce() -> Result<()>,
    ) -> Result<SecretString> {
        let client = self.client()?;
        let prompt = |prompt: moonkit_provider_setup::LoginPrompt| {
            emit(Event::Login {
                url: prompt.url,
                code: prompt.code.unwrap_or_default(),
                expires_in: prompt.expires_in,
            })
        };
        let grant = if let Some(callback) = callback {
            manual_login(&client, cancel, prompt, callback, check_revision).await?
        } else {
            client
                .login(cancel, |p| {
                    if prompt(p).is_err() {
                        cancel.cancel();
                    }
                })
                .await?
        };
        self.bind_grant(&grant)?;
        Ok(SecretString::from(grant.encode_secret()?))
    }

    // Only a new device exchange may establish the Copilot API origin.
    // Moonkit validates the HTTPS origin and githubcopilot.com domain.
    // An already pinned account (including refresh) must match exactly.
    fn bind_grant(&mut self, grant: &OAuthTokens) -> Result<()> {
        self.client()?.check_binding(grant)?;
        if self.provider.kind == "github-copilot" {
            self.provider.endpoint = grant.api_base_url().ok_or(Error::Invalid)?.into();
        }
        Ok(())
    }

    pub(super) fn connect(&self, secret: Option<&SecretString>) -> Result<Access> {
        let client = self.oauth.then(|| self.client()).transpose()?;
        self.connect_with(secret, client.as_ref(), &Transport::default())
    }

    fn connect_with(
        &self,
        secret: Option<&SecretString>,
        client: Option<&OAuthClient>,
        transport: &Transport,
    ) -> Result<Access> {
        let p = &self.provider;
        let grant = if self.oauth {
            let tokens =
                OAuthTokens::decode_secret(secret.ok_or(Error::NeedsKey)?.expose_secret())?;
            client.ok_or(Error::Invalid)?.check_binding(&tokens)?;
            if p.kind == "github-copilot" && tokens.api_base_url() != Some(p.endpoint.as_str()) {
                return Err(Error::NeedsKey);
            }
            Some(tokens)
        } else {
            None
        };
        let key = match &grant {
            Some(tokens) => Some(SecretString::from(tokens.access_token())),
            None => secret.cloned(),
        };
        let url = &p.endpoint;
        #[cfg(test)]
        let fixture = login_tests::ISSUER.try_with(|issuer| issuer.base()).ok();
        #[cfg(test)]
        let url = fixture.as_ref().unwrap_or(url);
        let endpoint = transport
            .endpoint(&p.id, url, key.as_ref().map(|s| s.expose_secret()))?
            .with_preset(&p.kind);
        let endpoint = match (p.kind.as_str(), grant) {
            ("openai-codex", Some(tokens)) => {
                endpoint.with_codex_account(tokens.account_id().ok_or(Error::NeedsKey)?)?
            },
            ("kimi-code", Some(_)) => endpoint.with_kimi_device_id(&p.id)?,
            ("openai-codex" | "github-copilot", None) => return Err(Error::NeedsKey),
            _ => endpoint,
        };
        Ok(Access { endpoint, key })
    }
}

impl Account {
    // A revision change invalidates a pending operation, but rotating an
    // otherwise unchanged grant still needs to preserve its new refresh
    // token. Sign-out, removal and replacement always invalidate the slot.
    fn check_grant(&self, state: &super::settings::Settings) -> Result<()> {
        let saved = state.account(&self.provider.id).map_err(|_| Error::Stale)?;
        if !saved.provider.ready
            || saved.slot != self.slot
            || saved.oauth != self.oauth
            || saved.provider.kind != self.provider.kind
            || saved.provider.endpoint != self.provider.endpoint
        {
            return Err(Error::Stale);
        }
        Ok(())
    }
}

impl Host {
    pub(super) async fn endpoint(
        &self,
        account: &Account,
        revision: u64,
        cancel: &CancellationToken,
    ) -> Result<Access> {
        let pool = super::worker::connection(self, account, revision)?;
        // Chats resolve independently of the single-use management helper.
        // Bound a stalled keyring or refresh even when no client timer runs.
        let operation = cancel.child_token();
        super::timed(
            std::time::Duration::from_secs(90),
            &operation,
            self.access_using(
                account,
                revision,
                &operation,
                pool.client.as_ref(),
                &pool.transport,
            ),
        )
        .await
    }

    async fn access_using(
        &self,
        account: &Account,
        revision: u64,
        cancel: &CancellationToken,
        client: Option<&OAuthClient>,
        transport: &Transport,
    ) -> Result<Access> {
        if cancel.is_cancelled() {
            return Err(Error::Cancelled);
        }
        let Some(slot) = account.slot else {
            if account.provider.has_key || !account.provider.ready {
                return Err(Error::NeedsKey);
            }
            return account.connect_with(None, client, transport);
        };
        let rotation = if account.oauth {
            Some(self.lock(&format!("refresh-{slot}.lock"), cancel).await?)
        } else {
            None
        };
        let host = self.clone();
        let current = account.clone();
        let secret = tokio::task::spawn_blocking(move || -> Result<_> {
            let state = host.current()?;
            state.check(revision)?;
            current.check_grant(&state)?;
            let secret = host.read_secret(&current)?;
            // A keyring prompt or a queued lock may outlive the account.
            host.current()?.check(revision)?;
            Ok(secret)
        })
        .await??;
        if cancel.is_cancelled() {
            return Err(Error::Cancelled);
        }
        // Validate the pinned API origin as well as the OAuth registration
        // before sending even a refresh request.
        let original = account.connect_with(Some(&secret), client, transport)?;
        let Some(client) = client else {
            return Ok(original);
        };
        let tokens = OAuthTokens::decode_secret(secret.expose_secret())?;
        let Some(updated) = client.refresh_if_needed(&tokens, cancel).await? else {
            return Ok(original);
        };
        if tokens.account_id() != updated.account_id() {
            return Err(Error::NeedsKey);
        }
        let replacement = SecretString::from(updated.encode_secret()?);
        let access = account.connect_with(Some(&replacement), Some(client), transport)?;
        let lock = self.lock("settings.lock", cancel).await?;
        let host = self.clone();
        let current = account.clone();
        let pending = cancel.child_token();
        let _on_drop = pending.clone().drop_guard();
        tokio::task::spawn_blocking(move || {
            // Both guards must outlive the blocking keyring write even if
            // its caller is dropped. Never race another refresh or signout.
            let _locks = (rotation, lock);
            let state = host.current()?;
            current.check_grant(&state)?;
            if pending.is_cancelled() {
                return Err(Error::Cancelled);
            }
            host.save_secret(&current, Some(&replacement))?;
            state.check(revision)
        })
        .await??;
        Ok(access)
    }
}

pub(super) async fn manual_login(
    client: &OAuthClient,
    cancel: &CancellationToken,
    prompt: impl FnOnce(moonkit_provider_setup::LoginPrompt) -> Result<()>,
    callback: super::Callback,
    check_revision: impl FnOnce() -> Result<()>,
) -> Result<OAuthTokens> {
    let pending = client.begin_browser()?;
    let challenge = pending.prompt();
    let ttl = std::time::Duration::from_secs(challenge.expires_in);
    prompt(challenge)?;
    let input = tokio::select! {
        biased;
        ()=cancel.cancelled()=>return Err(Error::Cancelled),
        ()=tokio::time::sleep(ttl)=>return Err(moonkit_provider_setup::Error::Expired.into()),
        input=callback=>input.map_err(|_|Error::Cancelled)??,
    };
    check_revision()?;
    Ok(pending.finish(input.expose_secret(), cancel).await?)
}

#[cfg(all(test, unix))]
mod lifecycle;
#[cfg(test)]
mod login_tests;

#[cfg(test)]
mod tests {
    use {super::*, crate::protocol::Draft};

    fn copilot(origin: &str, client: Option<&str>) -> Result<OAuthTokens> {
        let defaults = OAuthClient::defaults("github-copilot")?;
        let secret = serde_json::json!({
            "provider":"github-copilot","token_url":defaults.token_url,"client_id":client.unwrap_or(&defaults.client_id),
            "access_token":"synthetic-access","refresh_token":"synthetic-refresh","api_base_url":origin,
        });
        Ok(OAuthTokens::decode_secret(&secret.to_string())?)
    }

    #[tokio::test]
    async fn copilot_enterprise_origin_must_come_from_a_matching_registration() -> Result<()> {
        let enterprise = "https://api.enterprise.githubcopilot.com";
        let individual = "https://api.individual.githubcopilot.com";
        let draft = |origin: &str| Draft {
            alias: "Copilot".into(),
            kind: "github-copilot".into(),
            endpoint: origin.into(),
            ..Default::default()
        };
        assert!(Account::draft(draft(enterprise), None, true, false).is_err());
        assert!(copilot("https://api.githubcopilot.com.evil.invalid", None).is_err());
        let mut account = Account::draft(draft(individual), None, true, false)?;
        let wrong = copilot(enterprise, Some("wrong-registration"))?;
        assert!(account.bind_grant(&wrong).is_err());
        assert_eq!(account.provider.endpoint, individual);
        let grant = copilot(enterprise, None)?;
        let key = SecretString::from(grant.encode_secret()?);
        assert!(account.connect(Some(&key)).is_err());
        account.bind_grant(&grant)?;
        assert_eq!(account.provider.endpoint, enterprise);
        account.slot = Some(uuid::Uuid::new_v4());
        let kept = Account::draft(draft(enterprise), Some(&account), false, false)?;
        let _ = kept.connect(Some(&key))?;
        let changed = SecretString::from(copilot(individual, None)?.encode_secret()?);
        assert!(matches!(kept.connect(Some(&changed)), Err(Error::NeedsKey)));
        assert!(
            Account::draft(
                draft("https://other.githubcopilot.com"),
                Some(&account),
                true,
                false
            )
            .is_err()
        );
        Ok(())
    }
}
