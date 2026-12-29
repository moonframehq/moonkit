use std::{collections::HashMap, time::Duration};

use serde::{Deserialize, Serialize};

use crate::{Error, Result};

/// Capability and command name advertised by paired nodes.
pub const SYSTEM_EXEC_COMMAND: &str = "system.exec.v1";

/// Versioned request for executing a process on a paired node.
///
/// Arguments remain separate across the wire so the node never needs to invoke
/// a shell or reconstruct a command string. Deserialization checks the wire
/// shape only. Workers must also call [`Self::validate`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct SystemExecRequest {
    /// Executable name or path as requested by the host.
    pub program: String,
    /// Literal arguments after the program, including empty ones.
    #[serde(default)]
    pub args: Vec<String>,
    /// Directory to resolve against the worker's root, if supplied.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cwd: Option<String>,
    /// The entire environment supplied to the child.
    #[serde(default, skip_serializing_if = "HashMap::is_empty")]
    pub env: HashMap<String, String>,
    /// Requested milliseconds before the node applies its limit.
    pub timeout_ms: u64,
}

/// Exact names the host may forward.
pub const SAFE_ENV_ALLOWLIST: &[&str] = &["TERM", "LANG", "COLORTERM", "NO_COLOR", "FORCE_COLOR"];
/// Prefixes allowed for syntactically valid names.
pub const SAFE_ENV_PREFIX_ALLOWLIST: &[&str] = &["LC_"];

/// Whether this case-sensitive name is both valid and allowed.
#[must_use]
pub fn is_safe_remote_env_key(key: &str) -> bool {
    is_valid_env_key(key)
        && (SAFE_ENV_ALLOWLIST.contains(&key)
            || SAFE_ENV_PREFIX_ALLOWLIST
                .iter()
                .any(|prefix| key.starts_with(prefix)))
}

/// Select allowed keys on the sending side. Values pass through unchanged.
#[must_use]
pub fn filter_remote_env(env: &HashMap<String, String>) -> HashMap<String, String> {
    env.iter()
        .filter(|(key, _)| is_safe_remote_env_key(key))
        .map(|(key, value)| (key.clone(), value.clone()))
        .collect()
}

/// Check ASCII identifier syntax independently of the node allowlist.
#[must_use]
pub fn is_valid_env_key(key: &str) -> bool {
    let mut chars = key.chars();
    matches!(chars.next(), Some(ch) if ch.is_ascii_alphabetic() || ch == '_')
        && chars.all(|ch| ch.is_ascii_alphanumeric() || ch == '_')
}

impl SystemExecRequest {
    /// Build the host payload from separate words. As in the Moltis gateway,
    /// drop forbidden keys and saturate the requested milliseconds on overflow.
    #[must_use]
    pub fn for_host(
        program: String,
        args: Vec<String>,
        cwd: Option<&str>,
        env: Option<&HashMap<String, String>>,
        timeout: Duration,
    ) -> Self {
        Self {
            program,
            args,
            cwd: cwd.map(str::to_owned),
            env: env.map(filter_remote_env).unwrap_or_default(),
            timeout_ms: millis(timeout),
        }
    }

    /// Check incoming data without changing it. This grants no permission to run it.
    pub fn validate(&self) -> Result<()> {
        self.validate_strings()?;
        self.validate_env_keys()
    }

    /// Check arguments, directory, environment values and program in node order.
    /// Moltis performs local authorization and directory resolution between
    /// this step and [`Self::validate_env_keys`] to preserve error precedence.
    pub fn validate_strings(&self) -> Result<()> {
        if let Some(arg) = self.args.iter().find(|arg| arg.contains('\0')) {
            return Err(Error::ArgumentNul(arg.clone()));
        }
        if self.cwd.as_deref().is_some_and(|cwd| cwd.contains('\0'))
            || self.env.values().any(|value| value.contains('\0'))
        {
            return Err(Error::DirectoryOrValueNul);
        }
        if self.program.is_empty() || self.program.contains('\0') {
            return Err(Error::InvalidProgram);
        }
        Ok(())
    }

    /// Reject the whole request on any forbidden key, even if the host
    /// claims to have filtered it. Use after [`Self::validate_strings`].
    pub fn validate_env_keys(&self) -> Result<()> {
        if let Some(key) = self.env.keys().find(|key| !is_safe_remote_env_key(key)) {
            return Err(Error::ForbiddenKey(key.clone()));
        }
        Ok(())
    }

    /// Cap at the worker's whole milliseconds, then allow at least one
    /// millisecond even if either side specified zero.
    #[must_use]
    pub fn effective_timeout(&self, limit: Duration) -> Duration {
        Duration::from_millis(self.timeout_ms.min(millis(limit)).max(1))
    }
}

fn millis(duration: Duration) -> u64 {
    u64::try_from(duration.as_millis()).unwrap_or(u64::MAX)
}
