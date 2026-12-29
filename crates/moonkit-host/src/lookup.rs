use std::path::{Path, PathBuf};

#[cfg(target_os = "macos")]
use crate::search::BREW;
use crate::{Policy, SearchPath};

/// Whether the literal path names a regular file and, on Unix, has at
/// least one execute bit. Does not check ACLs, file format or launchability.
#[must_use]
pub fn is_executable(path: &Path) -> bool {
    let Ok(metadata) = path.metadata() else {
        return false;
    };
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        metadata.is_file() && metadata.permissions().mode() & 0o111 != 0
    }
    #[cfg(not(unix))]
    metadata.is_file()
}

impl SearchPath {
    /// Look up a bare name. Reject empty names and paths, even with a foreign
    /// separator. Moltis ranks standalone agy installations here. Sheprd's
    /// generic lookup stays in PATH order (see [resolve](Self::resolve)).
    #[must_use]
    pub fn find(&self, name: &str) -> Option<PathBuf> {
        if name.contains(['/', '\\']) || Path::new(name).file_name()? != name {
            return None;
        }
        if self.policy == Policy::Moltis && name == "agy" {
            // Stable within each rank, including unrelated users' .local/bin.
            let mut dirs: Vec<_> = self.dirs.iter().collect();
            dirs.sort_by_key(|dir| {
                if dir.ends_with(".local/bin") {
                    return 0;
                }
                #[cfg(target_os = "macos")]
                if BREW.iter().any(|brew| dir.as_path() == Path::new(brew)) {
                    return 1;
                }
                2
            });
            return dirs.into_iter().find_map(|dir| self.candidate(dir, name));
        }
        self.dirs.iter().find_map(|dir| self.candidate(dir, name))
    }

    /// Resolve a configured program.
    ///
    /// * Moonframe also accepts absolute paths and `~/`, checking the Windows
    ///   Sheprd installer after PATH for bare names.
    /// * Moltis checks paths with separators literally, including relative paths.
    /// * Sheprd takes names only. For agy, prefer known standalone locations
    ///   already on PATH over the IDE launcher.
    #[must_use]
    pub fn resolve(&self, program: &str) -> Option<PathBuf> {
        match self.policy {
            Policy::Moonframe => {
                if let Some(rest) = program.strip_prefix("~/") {
                    return self.explicit(&self.home.as_ref()?.join(rest));
                }
                let path = Path::new(program);
                if path.is_absolute() {
                    return self.explicit(path);
                }
                let found = self.find(program);
                #[cfg(windows)]
                if found.is_none() && path.file_name()? == program {
                    let dir = self.local.as_ref()?.join("Programs").join("Herdr UI");
                    return self.candidate(&dir, program);
                }
                found
            },
            Policy::Moltis => {
                if program.contains(['/', '\\']) {
                    let path = Path::new(program);
                    return is_executable(path).then(|| path.to_owned());
                }
                self.find(program)
            },
            Policy::SheprdAcp | Policy::SheprdClient => {
                if program == "agy" {
                    return self.standalone().or_else(|| self.find(program));
                }
                self.find(program)
            },
        }
    }

    /// Resolve alternatives in caller order. Pass only installed program
    /// names when detecting tools, excluding downloaders such as npx.
    #[must_use]
    pub fn first<'a>(&self, programs: impl IntoIterator<Item = &'a str>) -> Option<PathBuf> {
        programs.into_iter().find_map(|name| self.resolve(name))
    }

    fn explicit(&self, path: &Path) -> Option<PathBuf> {
        self.candidate(path.parent()?, path.file_name()?.to_str()?)
    }

    fn standalone(&self) -> Option<PathBuf> {
        #[cfg(windows)]
        let user = self.agy_bin();
        #[cfg(not(windows))]
        let user = self.home.as_ref().map(|home| home.join(".local/bin"));
        let preferred = user.into_iter();
        #[cfg(target_os = "macos")]
        let preferred = preferred.chain(BREW.map(PathBuf::from));
        preferred
            .filter(|dir| self.dirs.contains(dir))
            .find_map(|dir| self.candidate(&dir, "agy"))
    }

    #[cfg(not(windows))]
    fn candidate(&self, dir: &Path, name: &str) -> Option<PathBuf> {
        let path = dir.join(name);
        is_executable(&path).then_some(path)
    }

    #[cfg(windows)]
    fn candidate(&self, dir: &Path, name: &str) -> Option<PathBuf> {
        match self.policy {
            Policy::Moonframe | Policy::SheprdAcp => ["exe", "cmd", "bat"]
                .into_iter()
                .map(|ext| dir.join(name).with_extension(ext))
                .find(|path| path.is_file()),
            Policy::SheprdClient | Policy::Moltis => [".exe", ".cmd", ".bat", ""]
                .into_iter()
                .map(|suffix| dir.join(format!("{name}{suffix}")))
                .find(|path| path.is_file()),
        }
    }
}
