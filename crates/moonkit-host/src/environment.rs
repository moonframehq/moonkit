use std::{env, ffi::OsString, path::PathBuf};

/// Discovery inputs for a single launch. Missing fields stay missing.
/// Supply the host's own values when building a path over SSH.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Environment {
    /// Inherited PATH, including any empty entries.
    pub path: Option<OsString>,
    /// Base for user installations and Moonframe's `~/` expansion.
    pub home: Option<PathBuf>,
    /// Windows LOCALAPPDATA. Ignored on other platforms.
    pub local_app_data: Option<PathBuf>,
}

impl Environment {
    /// Read only the discovery variables of this process.
    #[must_use]
    pub fn current() -> Self {
        Self::from_env(|key| env::var_os(key))
    }

    /// Read PATH and nonempty HOME, falling back to nonempty USERPROFILE on
    /// Windows only. On Windows also read nonempty LOCALAPPDATA.
    #[must_use]
    pub fn from_env(get: impl Fn(&str) -> Option<OsString>) -> Self {
        let folder = |key: &str| get(key).filter(|v| !v.is_empty()).map(PathBuf::from);
        let windows_folder = |key| {
            if cfg!(windows) {
                folder(key)
            } else {
                None
            }
        };
        Self {
            path: get("PATH"),
            home: folder("HOME").or_else(|| windows_folder("USERPROFILE")),
            local_app_data: windows_folder("LOCALAPPDATA"),
        }
    }
}
