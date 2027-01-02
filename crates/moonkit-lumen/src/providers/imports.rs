//! Explicit local imports. Listing sources only consults Moonkit's catalog.
//! A reviewed request grants access to one source and its preset audience.
//! Never probe for other credentials, paths, or a fallback source.
use {
    crate::protocol::{Draft, ImportSource},
    moonkit_provider_setup::{
        AuthType, CredentialHost, KeySource, OAuthTokens, known_providers, resolve_api_key,
    },
    secrecy::{ExposeSecret, SecretString},
    secrecy08::{ExposeSecret as _, Secret},
};

use super::{
    error::{Error, Result},
    settings::Account,
};

const CODEX: &str = "codex-cli";

pub(super) fn options() -> Vec<ImportSource> {
    let mut sources = Vec::new();
    for provider in known_providers() {
        let Some(audience) = provider
            .api_root()
            .filter(|url| url.starts_with("https://"))
        else {
            continue;
        };
        let mut add = |source: String, label: String| {
            sources.push(ImportSource {
                source,
                kind: provider.name.into(),
                label,
                audience: audience.into(),
            })
        };
        if cfg!(unix) && provider.name == "openai-codex" {
            add(CODEX.into(), "Codex CLI (~/.codex/auth.json)".into());
            continue;
        }
        if provider.auth_type != AuthType::ApiKey || provider.is_local_only() {
            continue;
        }
        if let Some(key) = provider.env_key {
            add(format!("env:{key}"), format!("Environment variable {key}"));
        }
        // Only the selected pair is exposed to Moonkit. No other variable
        // may silently win due to ambient precedence.
        for selector in ["MOLTIS_PROVIDER", "PROVIDER"] {
            for key in ["MOLTIS_API_KEY", "API_KEY"] {
                add(
                    format!("env:{selector}+{key}"),
                    format!("{key} when {selector} selects {}", provider.display_name),
                );
            }
        }
    }
    sources
}

struct SelectedEnvironment<'a, F> {
    selector: Option<&'a str>,
    key: &'a str,
    read: F,
}

impl<F: Fn(&str) -> Option<String>> CredentialHost for SelectedEnvironment<'_, F> {
    fn key(&self, _: &str, _: &str) -> moonkit_provider_setup::Result<Option<Secret<String>>> {
        Ok(None)
    }

    fn environment(&self, name: &str) -> Option<Secret<String>> {
        if name != self.key && self.selector != Some(name) {
            return None;
        }
        (self.read)(name).map(Secret::new)
    }
}

fn api_key(review: &ImportSource, read: impl Fn(&str) -> Option<String>) -> Result<SecretString> {
    let names = review.source.strip_prefix("env:").ok_or(Error::Import)?;
    let (selector, key) = names
        .split_once('+')
        .map_or((None, names), |(a, b)| (Some(a), b));
    let selected = SelectedEnvironment {
        selector,
        key,
        read,
    };
    let (origin, value) =
        resolve_api_key(&review.kind, &review.kind, &Default::default(), &selected)
            .map_err(|_| Error::Import)?
            .ok_or(Error::Import)?;
    match origin {
        KeySource::Environment(name) if selector.is_none() && key == name => {},
        KeySource::GenericEnvironment {
            selector: name,
            key: variable,
        } if selector == Some(name) && variable == key => {},
        KeySource::Config
        | KeySource::Store
        | KeySource::Environment(_)
        | KeySource::GenericEnvironment { .. } => return Err(Error::Import),
    }
    Ok(SecretString::from(value.expose_secret().as_str()))
}

pub(super) fn approved(
    kind: &str,
    source: &str,
    audience: &str,
    alias: String,
    consent: bool,
) -> Result<(Account, SecretString)> {
    read_approved(
        ImportSource {
            kind: kind.into(),
            source: source.into(),
            audience: audience.into(),
            label: String::new(),
        },
        alias,
        consent,
        |key| std::env::var(key).ok(),
        || {
            #[cfg(unix)]
            {
                let home = crate::platform::home_dir()
                    .filter(|path| path.is_absolute())
                    .ok_or(Error::Import)?;
                codex_file(&home)
            }
            #[cfg(not(unix))]
            Err(Error::Import)
        },
    )
}

fn read_approved(
    input: ImportSource,
    alias: String,
    consent: bool,
    read: impl Fn(&str) -> Option<String>,
    codex: impl FnOnce() -> Result<SecretString>,
) -> Result<(Account, SecretString)> {
    if !consent {
        return Err(Error::Import);
    }
    let review = options()
        .into_iter()
        .find(|r| r.kind == input.kind && r.source == input.source && r.audience == input.audience)
        .ok_or(Error::Import)?;
    let oauth = review.source == CODEX;
    let account = Account::draft(
        Draft {
            alias,
            kind: review.kind.clone(),
            endpoint: review.audience.clone(),
            ..Default::default()
        },
        None,
        oauth,
        !oauth,
    )?;
    if account.provider.endpoint != review.audience || account.provider.kind != review.kind {
        return Err(Error::Import);
    }
    let secret = if oauth {
        let raw = codex()?;
        let tokens = OAuthTokens::import_codex(raw.expose_secret()).map_err(|_| Error::Import)?;
        let access = tokens.access_token();
        if tokens.account_id().is_none_or(str::is_empty) || account.provider.alias.contains(access)
        {
            return Err(Error::Import);
        }
        SecretString::from(tokens.encode_secret().map_err(|_| Error::Import)?)
    } else {
        api_key(&review, read)?
    };
    let raw = secret.expose_secret();
    if raw.is_empty()
        || raw.trim() != raw
        || raw.len() > crate::providers::credentials::LIMIT
        || raw.chars().any(char::is_control)
        || account.provider.alias.contains(raw)
        || account.provider.endpoint.contains(raw)
    {
        return Err(Error::Import);
    }
    Ok((account, secret))
}

/// Both components are opened without following links. Check permissions
/// on the opened descriptors to avoid a path check/open race. Do not alter
/// the source credential file or its directory.
#[cfg(unix)]
fn codex_file(home: &std::path::Path) -> Result<SecretString> {
    use {
        rustix::fs::{Mode, OFlags, open, openat},
        std::{fs::File, io::Read, os::unix::fs::MetadataExt},
        zeroize::Zeroizing,
    };

    let flags = OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::CLOEXEC;
    let directory = File::from(
        open(
            home.join(".codex"),
            flags | OFlags::DIRECTORY,
            Mode::empty(),
        )
        .map_err(|_| Error::Import)?,
    );
    let uid = rustix::process::getuid().as_raw();
    let meta = directory.metadata().map_err(|_| Error::Import)?;
    if meta.uid() != uid || meta.mode() & 0o022 != 0 {
        return Err(Error::Import);
    }
    let file = File::from(
        openat(
            &directory,
            "auth.json",
            flags | OFlags::NONBLOCK,
            Mode::empty(),
        )
        .map_err(|_| Error::Import)?,
    );
    let meta = file.metadata().map_err(|_| Error::Import)?;
    if !meta.is_file() || meta.uid() != uid || meta.mode() & 0o077 != 0 || meta.nlink() != 1 {
        return Err(Error::Import);
    }
    let mut data = Zeroizing::new(Vec::new());
    let max = crate::protocol::REQUEST_LIMIT;
    file.take(max as u64 + 1)
        .read_to_end(&mut data)
        .map_err(|_| Error::Import)?;
    if data.len() > max {
        return Err(Error::Import);
    }
    Ok(SecretString::from(
        std::str::from_utf8(&data).map_err(|_| Error::Import)?,
    ))
}

#[cfg(test)]
mod tests;
