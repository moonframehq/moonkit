//! Single-file transactions. No data is written until all replacements
//! succeed in memory. Publish a complete file in the same directory.

use std::{
    io::{self, Write},
    path::Path,
};

use {
    acp::v1::Diff,
    cap_std::fs::{Dir, Metadata, OpenOptions},
    serde::Deserialize,
    serde_json::{Value, json},
    uuid::Uuid,
};

use super::{files, invalid};

pub(super) const MAX_EDITS: usize = 64;
const MAX_EDIT_BYTES: usize = 1024 * 1024;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Edit<'a> {
    #[serde(alias = "old_string")]
    old: &'a str,
    #[serde(alias = "new_string")]
    new: &'a str,
    replace_all: Option<bool>,
}

impl Edit<'_> {
    fn all(&self) -> bool {
        self.replace_all.unwrap_or(false)
    }

    fn apply(&self, text: &str, step: usize) -> io::Result<(String, usize)> {
        if self.old.is_empty() || self.old.contains('\0') || self.new.contains('\0') {
            return Err(invalid());
        }
        let count = text.matches(self.old).count();
        if count == 0 || (count > 1 && !self.all()) {
            return Err(io::Error::other(format!(
                "Edit {step} matched {count} passages. Expected one exact match unless replace_all is true"
            )));
        }
        let growth = self
            .new
            .len()
            .saturating_sub(self.old.len())
            .saturating_mul(count);
        if text.len().saturating_add(growth) > MAX_EDIT_BYTES {
            return Err(io::Error::new(
                io::ErrorKind::FileTooLarge,
                "Edit exceeds 1 MiB",
            ));
        }
        Ok((text.replace(self.old, self.new), count))
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum EditKind {
    Single,
    Multiple,
}

fn edits<'a>(args: &'a Value, kind: EditKind) -> io::Result<Vec<Edit<'a>>> {
    if kind == EditKind::Single {
        return Ok(vec![Edit {
            old: args["old"].as_str().ok_or_else(invalid)?,
            new: args["new"].as_str().ok_or_else(invalid)?,
            replace_all: None,
        }]);
    }
    let items = args["edits"]
        .as_array()
        .filter(|a| (1..=MAX_EDITS).contains(&a.len()))
        .ok_or_else(invalid)?;
    items
        .iter()
        .map(|v| Edit::deserialize(v).map_err(|_| invalid()))
        .collect()
}

/// Approval runs before workspace access. Show numbered exact strings in
/// corresponding rows so deletions, trailing whitespace, and line endings
/// are unambiguous even when later steps edit earlier replacements.
pub(super) fn preview(path: &str, args: &Value) -> Option<Diff> {
    let edits = edits(args, EditKind::Multiple).ok()?;
    let rows = |old: bool| {
        edits
            .iter()
            .enumerate()
            .map(|(index, edit)| {
                let scope = if edit.all() {
                    "all matches"
                } else {
                    "one match"
                };
                let value = if old {
                    edit.old
                } else {
                    edit.new
                };
                format!("{}. {scope}: {}", index + 1, Value::from(value))
            })
            .collect::<Vec<_>>()
            .join("\n")
    };
    Some(Diff::new(path.to_owned(), rows(false)).old_text(Some(rows(true))))
}

fn stage(
    dir: &Dir,
    data: &str,
    original: Option<&Metadata>,
    publish: impl FnOnce(&Path) -> io::Result<()>,
) -> io::Result<()> {
    let mut options = OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use cap_std::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let temp = format!(".moltis-{}", Uuid::new_v4());
    let mut file = dir.open_with(&temp, &options)?;
    let result = (|| {
        file.write_all(data.as_bytes())?;
        if let Some(original) = original {
            file.set_permissions(original.permissions())?;
        }
        file.sync_all()?;
        let staged = file.metadata()?;
        if !same_file(&staged, &dir.symlink_metadata(&temp)?) {
            return Err(io::Error::other("Staged file changed"));
        }
        publish(Path::new(&temp))
    })();
    if let Err(error) = result {
        drop(file);
        let _ = dir.remove_file(&temp);
        return Err(error);
    }
    // The data flush predates the link/rename. Flush the pinned parent
    // after publication and removal of the temporary link, before the
    // conversation can checkpoint this action as complete.
    let uncertain = |error| io::Error::other(super::Uncertain(error));
    if original.is_none() {
        dir.remove_file(&temp).map_err(uncertain)?;
    }
    #[cfg(unix)]
    rustix::fs::fsync(dir).map_err(|error| uncertain(error.into()))?;
    // Windows has no POSIX directory fsync. Flush the published handle.
    #[cfg(not(unix))]
    file.sync_all().map_err(uncertain)?;
    Ok(())
}

fn same_file(left: &Metadata, right: &Metadata) -> bool {
    #[cfg(unix)]
    {
        use cap_std::fs::MetadataExt;
        if left.dev() != right.dev() || left.ino() != right.ino() || right.nlink() != 1 {
            return false;
        }
    }
    right.is_file()
        && left.len() == right.len()
        && left.permissions() == right.permissions()
        && left.modified().ok() == right.modified().ok()
}

pub(super) fn create(
    root: &Dir,
    path: &Path,
    args: &Value,
    check: impl FnOnce() -> io::Result<()>,
) -> io::Result<Value> {
    let (dir, name) = files::parent(root, path, true)?;
    let content = args["content"].as_str().ok_or_else(invalid)?;
    if content.contains('\0') || content.len() > MAX_EDIT_BYTES {
        return Err(invalid());
    }
    // A hard link atomically creates the name only if it does not exist.
    stage(&dir, content, None, |temp| {
        check()?;
        dir.hard_link(temp, &dir, name)
    })?;
    Ok(json!({"created":path}))
}

pub(super) fn apply(
    root: &Dir,
    path: &Path,
    args: &Value,
    kind: EditKind,
    check: impl FnOnce() -> io::Result<()>,
) -> io::Result<Value> {
    let edits = edits(args, kind)?;
    let (dir, name) = files::parent(root, path, true)?;
    let file = files::open(&dir, name, true)?;
    // Concurrent tool calls on the same original inode must not race the
    // final comparison and rename. Also recheck non-cooperating writers.
    #[cfg(unix)]
    let _lock = {
        let handle = file.try_clone()?.into_std();
        handle.try_lock()?;
        handle
    };
    let original = file.metadata()?;
    let text = files::text(&file, MAX_EDIT_BYTES)?;
    let mut updated = text.clone();
    let mut counts = Vec::with_capacity(edits.len());
    for (index, edit) in edits.iter().enumerate() {
        let (next, count) = edit.apply(&updated, index + 1)?;
        counts.push(count);
        updated = next;
    }
    stage(&dir, &updated, Some(&original), |temp| {
        let current = files::open(&dir, name, false)?;
        if !same_file(&original, &current.metadata()?)
            || files::text(&current, MAX_EDIT_BYTES)? != text
        {
            return Err(io::Error::other("File changed during edit"));
        }
        check()?;
        dir.rename(temp, &dir, name)
    })?;
    if kind == EditKind::Single {
        return Ok(json!({"edited":path}));
    }
    Ok(json!({"edited":path,"edits_applied":counts.len(),"replacements_per_edit":counts}))
}
