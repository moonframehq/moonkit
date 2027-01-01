//! Bounded discovery shared by glob, grep and legacy literal search.
//! Only parse rules read through our directory capability. Never ask a
//! walker to consult host Git configuration or follow workspace symlinks.

use std::{
    cmp::Reverse,
    io,
    path::{Path, PathBuf},
};

use {
    cap_std::{fs::Dir, time::SystemTime},
    ignore::gitignore::{Gitignore, GitignoreBuilder},
};

use super::{files, invalid};

const ENTRIES: usize = 2048;
const RULE_BUDGET: usize = 256 * 1024;

pub(super) struct Candidates {
    pub files: Vec<(PathBuf, Option<SystemTime>)>,
    pub truncated: bool,
}

struct Walk {
    result: Candidates,
    rules: Vec<Gitignore>,
    remaining_rules: usize,
    remaining_entries: usize,
}

impl Walk {
    fn add_rules(&mut self, dir: &Dir, folder: &Path) -> io::Result<()> {
        for name in [".gitignore", ".ignore"] {
            let file = match files::open(dir, Path::new(name), false) {
                Ok(file) => file,
                Err(error) if error.kind() == io::ErrorKind::NotFound => continue,
                Err(error) => return Err(error),
            };
            let text = files::text(&file, self.remaining_rules)?;
            self.remaining_rules -= text.len();
            let mut builder = GitignoreBuilder::new(folder);
            for line in text.lines() {
                if line.len() > files::MAX_PATH {
                    return Err(invalid());
                }
                builder.add_line(None, line).map_err(io::Error::other)?;
            }
            self.rules.push(builder.build().map_err(io::Error::other)?);
        }
        Ok(())
    }

    fn ignored(&self, path: &Path, directory: bool) -> bool {
        self.rules
            .iter()
            .rev()
            .map(|rules| rules.matched(path, directory))
            .find(|rule| !rule.is_none())
            .is_some_and(|rule| rule.is_ignore())
    }

    fn visit(&mut self, dir: &Dir, folder: &Path) -> io::Result<()> {
        self.add_rules(dir, folder)?;
        for entry in dir.entries()? {
            if self.remaining_entries == 0 {
                self.result.truncated = true;
                break;
            }
            self.remaining_entries -= 1;
            let entry = entry?;
            let name = entry.file_name();
            let path = folder.join(&name);
            if files::validate(&path).is_err() {
                continue;
            }
            let kind = entry.file_type()?;
            if self.ignored(&path, kind.is_dir()) {
                continue;
            }
            if kind.is_dir() {
                let depth = self.rules.len();
                let result = files::directory(dir, Path::new(&name))
                    .and_then(|child| self.visit(&child, &path));
                self.rules.truncate(depth);
                if result.is_err() {
                    self.result.truncated = true;
                }
            } else if kind.is_file() {
                let Ok(meta) = dir.symlink_metadata(&name) else {
                    continue;
                };
                if meta.is_file() && files::permitted(&meta, false).is_ok() {
                    self.result.files.push((path, meta.modified().ok()));
                }
            }
        }
        Ok(())
    }
}

pub(super) fn collect(root: &Dir, path: &Path, glob: bool) -> io::Result<Candidates> {
    files::validate(path)?;
    let mut walk = Walk {
        result: Candidates {
            files: Vec::new(),
            truncated: false,
        },
        rules: Vec::new(),
        remaining_rules: RULE_BUDGET,
        remaining_entries: ENTRIES,
    };
    let mut dir = files::directory(root, Path::new("."))?;
    let mut folder = PathBuf::new();
    let mut parts = path.iter().filter(|part| *part != ".").peekable();
    while let Some(component) = parts.next() {
        walk.add_rules(&dir, &folder)?;
        folder.push(component);
        let meta = dir.symlink_metadata(component)?;
        if meta.is_file() && !glob && parts.peek().is_none() {
            files::permitted(&meta, false)?;
            walk.result.files.push((folder, meta.modified().ok()));
            return Ok(walk.result);
        }
        if walk.ignored(&folder, true) {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "Ignored search directory",
            ));
        }
        dir = files::directory(&dir, Path::new(component))?;
    }
    walk.visit(&dir, &folder)?;
    if glob {
        walk.result
            .files
            .sort_unstable_by(|(a, ta), (b, tb)| (Reverse(ta), a).cmp(&(Reverse(tb), b)));
    } else {
        walk.result.files.sort_unstable_by(|a, b| a.0.cmp(&b.0));
    }
    Ok(walk.result)
}
