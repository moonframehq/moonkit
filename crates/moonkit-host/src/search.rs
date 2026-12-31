use std::{
    env,
    ffi::{OsStr, OsString},
    path::PathBuf,
};

use crate::{Environment, Error, Result};

/// Which caller's install locations and executable rules to use.
/// All four append user directories after inherited PATH, then on Unix
/// Homebrew and /usr/local/bin. Only Moltis drops inherited empty entries.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum Policy {
    /// Includes Claude and Nix instead of asdf, then Unix system tools.
    Moonframe,
    /// Agent management, including asdf. Keeps duplicates.
    SheprdClient,
    /// As for the client, plus Windows agy, muse and omp installers.
    SheprdAcp,
    /// Service discovery. Skip additions already present, retaining inherited duplicates.
    Moltis,
}

const COMMON: [&str; 6] = [
    ".local/bin",
    ".cargo/bin",
    ".bun/bin",
    ".npm-global/bin",
    ".opencode/bin",
    ".volta/bin",
];
const MISE: &str = ".local/share/mise/shims";
pub(crate) const BREW: [&str; 2] = ["/opt/homebrew/bin", "/usr/local/bin"];

/// Ordered directories and the rules to resolve programs in them.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SearchPath {
    pub(crate) policy: Policy,
    pub(crate) dirs: Vec<PathBuf>,
    pub(crate) home: Option<PathBuf>,
    pub(crate) local: Option<PathBuf>,
}

impl Environment {
    /// Parse the supplied PATH verbatim. No installation directories are added,
    /// even for a missing PATH. An explicit empty entry means the current directory.
    #[must_use]
    pub fn exact(&self, policy: Policy) -> SearchPath {
        SearchPath {
            policy,
            dirs: self.path.iter().flat_map(env::split_paths).collect(),
            home: self.home.clone(),
            local: self.local_app_data.clone(),
        }
    }

    /// Append only the selected caller's defaults, without probing the filesystem.
    #[must_use]
    pub fn search(&self, policy: Policy) -> SearchPath {
        let mut search = self.exact(policy);
        if policy == Policy::Moltis {
            search.dirs.retain(|dir| !dir.as_os_str().is_empty());
        }
        let mut extra = Vec::new();
        if let Some(home) = &self.home {
            let tail: &[&str] = match policy {
                Policy::Moonframe => &[".claude/local", MISE, ".nix-profile/bin"],
                Policy::SheprdClient | Policy::SheprdAcp | Policy::Moltis => &[MISE, ".asdf/shims"],
            };
            extra.extend(COMMON.iter().chain(tail).map(|dir| home.join(dir)));
        }
        #[cfg(windows)]
        if policy == Policy::SheprdAcp {
            extra.extend(search.agy_bin());
            if let Some(local) = &self.local_app_data {
                extra.push(local.join("Programs").join("muse"));
                extra.push(local.join("omp"));
            }
        }
        if cfg!(unix) {
            extra.extend(BREW.map(PathBuf::from));
            if policy == Policy::Moonframe {
                extra.extend(["/run/current-system/sw/bin", "/usr/bin"].map(PathBuf::from));
            }
        }
        for dir in extra {
            if policy != Policy::Moltis || !search.dirs.contains(&dir) {
                search.dirs.push(dir);
            }
        }
        search
    }

    /// Sheprd updater only. Merge login PATH, process PATH and client defaults,
    /// keeping the first occurrence of each nonempty directory. The caller
    /// supplies the login shell result, if available.
    #[must_use]
    pub fn sheprd_update(&self, login: Option<&OsStr>) -> SearchPath {
        let mut search = self.search(Policy::SheprdClient);
        #[cfg(windows)]
        search.dirs.extend(search.agy_bin());
        let mut seen = std::collections::HashSet::new();
        search.dirs = login
            .into_iter()
            .flat_map(env::split_paths)
            .chain(search.dirs)
            .filter(|dir| !dir.as_os_str().is_empty() && seen.insert(dir.clone()))
            .collect();
        search
    }
}

impl SearchPath {
    /// Directories in child PATH order, before any program-specific preference.
    #[must_use]
    pub fn directories(&self) -> &[PathBuf] {
        &self.dirs
    }

    /// Encode a child PATH, preserving explicitly supplied empty entries.
    /// Returns [`Error::EmptySearchPath`] for zero directories because an
    /// empty PATH can cause a child to search its working directory.
    pub fn join(&self) -> Result<OsString> {
        if self.dirs.is_empty() {
            return Err(Error::EmptySearchPath);
        }
        Ok(env::join_paths(&self.dirs)?)
    }

    #[cfg(windows)]
    pub(crate) fn agy_bin(&self) -> Option<PathBuf> {
        self.local
            .clone()
            .or_else(|| {
                self.home
                    .as_ref()
                    .map(|home| home.join("AppData").join("Local"))
            })
            .map(|base| base.join("agy").join("bin"))
    }
}
