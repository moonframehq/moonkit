//! Bind this single-request helper to the transport's approved profile.
//! The remote client waits for the echoed challenge before writing any part
//! of a request. SSH itself authenticates the execution host.
use std::{ffi::OsString, io::Write};

use {
    crate::protocol::{Operation, Request, VERSION},
    uuid::{Uuid, Variant, Version},
};

use super::error::{Error, Result};

pub(super) struct Session {
    profile: Option<String>,
    pub(super) imports_allowed: bool,
}

impl Session {
    pub(super) fn start(output: impl Write) -> Result<Self> {
        Self::handshake(|name| std::env::var_os(name), output)
    }

    fn handshake(read: impl Fn(&str) -> Option<OsString>, mut output: impl Write) -> Result<Self> {
        let marker = read("SHEPRD_PROVIDER_REMOTE");
        let profile = read("SHEPRD_PROVIDER_REMOTE_PROFILE");
        let nonce = read("SHEPRD_PROVIDER_REMOTE_NONCE");
        if marker.is_none() && profile.is_none() && nonce.is_none() {
            return Ok(Self {
                profile: None,
                imports_allowed: !["SSH_CONNECTION", "SSH_CLIENT", "SSH_TTY"]
                    .iter()
                    .any(|key| read(key).is_some()),
            });
        }
        let text = |value: Option<OsString>| {
            value
                .and_then(|v| v.into_string().ok())
                .ok_or(Error::Protocol)
        };
        let profile = text(profile)?;
        let nonce = text(nonce)?;
        let id = Uuid::parse_str(&nonce).map_err(|_| Error::Protocol)?;
        if text(marker)? != "1"
            || !matches!(profile.as_str(), "simple" | "sheprd")
            || id.get_version() != Some(Version::Random)
            || id.get_variant() != Variant::RFC4122
            || !id.hyphenated().to_string().eq_ignore_ascii_case(&nonce)
        {
            return Err(Error::Protocol);
        }
        serde_json::to_writer(
            &mut output,
            &serde_json::json!({
                "version":VERSION, "capability":"manage-providers", "profile":profile, "nonce":nonce,
            }),
        )?;
        output.write_all(b"\n")?;
        output.flush()?;
        Ok(Self {
            profile: Some(profile),
            imports_allowed: false,
        })
    }

    pub(super) fn authorize(&self, request: &Request) -> Result<()> {
        if self
            .profile
            .as_ref()
            .is_some_and(|profile| profile != &request.profile)
            || (!self.imports_allowed && matches!(request.op, Operation::Import { .. }))
        {
            return Err(Error::Protocol);
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests;
