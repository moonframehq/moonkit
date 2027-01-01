//! The helper process inherits a single application's storage and process policy.
use std::{
    ffi::OsStr,
    io,
    path::{Path, PathBuf},
    process::Command,
    sync::OnceLock,
};

use secrecy::SecretString;

static PLATFORM: OnceLock<&'static dyn Platform> = OnceLock::new();

/// Process-wide services supplied by the embedding executable. Paths must
/// refer to the current user's private directories. Credential names are
/// opaque keys scoped to one profile, account, destination and generation.
/// Never print or log credentials. Deleting a missing secret must succeed.
pub trait Platform: Sync {
    /// System message for new sessions. Keep this stable when reopening a session.
    fn instructions(&self) -> &'static str;
    fn config_dir(&self) -> io::Result<PathBuf>;
    fn config_root(&self) -> io::Result<PathBuf>;
    fn state_dir(&self) -> Option<PathBuf>;
    fn home_dir(&self) -> Option<PathBuf>;
    fn read_secret(&self, dir: &Path, name: &str) -> io::Result<Option<SecretString>>;
    fn save_secret(&self, dir: &Path, name: &str, value: Option<&SecretString>) -> io::Result<()>;
    /// Apply any executable sealing and console policy before launch.
    fn command(&self, program: &OsStr) -> Command {
        Command::new(program)
    }
    /// Only return a catalog for an exact match to a trusted built-in
    /// command, arguments and environment. Execution still requires approval.
    fn builtin(&self, _server: &acp::v1::McpServerStdio) -> Option<Vec<serde_json::Value>> {
        None
    }
    /// Optional allocator maintenance after a burst of activity.
    fn release_memory(&self) {}
}

/// Bind a dedicated helper to one application before invoking its entry point.
/// Refuse rebinding because it could transfer credentials between applications.
pub fn install(platform: &'static dyn Platform) -> crate::Result<()> {
    PLATFORM
        .set(platform)
        .map_err(|_| crate::Error::AlreadyInstalled)
}

pub(crate) fn get() -> Option<&'static dyn Platform> {
    PLATFORM.get().copied()
}

pub(crate) fn command(program: impl AsRef<OsStr>) -> Command {
    get().map_or_else(
        || Command::new(program.as_ref()),
        |app| app.command(program.as_ref()),
    )
}

#[derive(Debug, thiserror::Error)]
#[error("No configuration directory is available")]
pub(crate) struct PathError(#[source] io::Error);

pub(crate) fn config_dir() -> Result<PathBuf, PathError> {
    required().and_then(Platform::config_dir).map_err(PathError)
}
#[cfg(all(unix, feature = "local"))]
pub(crate) fn config_root() -> Result<PathBuf, PathError> {
    required()
        .and_then(Platform::config_root)
        .map_err(PathError)
}
pub(crate) fn state_dir() -> Option<PathBuf> {
    get().and_then(Platform::state_dir)
}
#[cfg(unix)]
pub(crate) fn home_dir() -> Option<PathBuf> {
    get().and_then(Platform::home_dir)
}
pub(crate) fn required() -> io::Result<&'static dyn Platform> {
    get().ok_or_else(|| io::Error::other("Lumen host is not installed"))
}

#[cfg(test)]
pub(crate) mod tests;
