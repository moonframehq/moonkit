//! Never bind a live checkout. A host Unix socket, FIFO, submount, hard link
//! or symlink in it could otherwise carry authority beyond the grant.

use std::{
    ffi::OsStr,
    fs::{self, File},
    io::{self, Read},
    os::{
        fd::AsRawFd,
        unix::{
            ffi::OsStrExt,
            fs::{MetadataExt, PermissionsExt},
        },
    },
    path::{Path, PathBuf},
    sync::Arc,
};

use rustix::fs::{CWD, Dir, Mode, OFlags, ResolveFlags, openat2};

const MAX_BYTES: u64 = 128 * 1024 * 1024;
const MAX_ENTRIES: usize = 32_768;
const MAX_DEPTH: usize = 64;

pub(super) struct Snapshot(PathBuf);

impl Snapshot {
    pub(super) fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for Snapshot {
    fn drop(&mut self) {
        // Directory cleanup may require thousands of filesystem calls.
        let path = std::mem::take(&mut self.0);
        tokio::task::spawn_blocking(move || fs::remove_dir_all(path));
    }
}

pub(super) async fn prepare(cwd: &Path) -> io::Result<Snapshot> {
    let cwd = cwd.to_owned();
    let active = Arc::new(());
    let watch = Arc::downgrade(&active);
    let dir = tokio::task::spawn_blocking(move || {
        let root = File::from(openat2(
            CWD,
            &cwd,
            OFlags::DIRECTORY | OFlags::CLOEXEC,
            Mode::empty(),
            ResolveFlags::NO_SYMLINKS,
        )?);
        let actual = fs::read_link(fd_path(&root))?;
        if !allowed_root(&actual) {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "Choose a project directory",
            ));
        }
        let dir = tempfile::Builder::new()
            .prefix(".sheprd-shell-")
            .permissions(fs::Permissions::from_mode(0o700))
            .tempdir_in("/tmp")?;
        let mut budget = Budget {
            bytes: MAX_BYTES,
            entries: MAX_ENTRIES,
            watch,
        };
        budget.copy_dir(&root, dir.path(), MAX_DEPTH)?;
        Ok::<_, io::Error>(dir)
    })
    .await
    .map_err(io::Error::other)??;
    drop(active);
    Ok(Snapshot(dir.keep()))
}

fn allowed_root(root: &Path) -> bool {
    if !root.is_absolute()
        || root.components().count() < 3
        || std::env::var_os("HOME").is_some_and(|home| root == Path::new(&home))
        || ["/dev", "/etc", "/proc", "/run", "/sys", "/usr", "/var/lib"]
            .iter()
            .any(|path| root.starts_with(path))
    {
        return false;
    }
    !root.iter().any(|name| {
        name == ".ssh"
            || name == ".gnupg"
            || name == ".aws"
            || name == ".config"
            || name == ".kube"
            || name == ".git"
    })
}

fn excluded(name: &OsStr) -> bool {
    let lower = name.as_bytes().to_ascii_lowercase();
    lower.starts_with(b".")
        || matches!(
            lower.as_slice(),
            b"target"
                | b"node_modules"
                | b"credentials"
                | b"secrets"
                | b"auth.json"
                | b"id_rsa"
                | b"id_dsa"
                | b"id_ed25519"
                | b"id_ecdsa"
                | b"keyring"
        )
        || [
            b".pem".as_slice(),
            b".p12",
            b".pfx",
            b".key",
            b".env",
            b".keystore",
        ]
        .iter()
        .any(|suffix| lower.ends_with(suffix))
        || lower.starts_with(b"credentials.")
        || lower.starts_with(b"secrets.")
}

fn fd_path(file: &File) -> String {
    format!("/proc/self/fd/{}", file.as_raw_fd())
}

struct Budget {
    bytes: u64,
    entries: usize,
    watch: std::sync::Weak<()>,
}

fn too_large() -> io::Error {
    io::Error::new(
        io::ErrorKind::FileTooLarge,
        "Workspace exceeds shell snapshot limits",
    )
}

impl Budget {
    fn copy_dir(&mut self, source: &File, dest: &Path, depth: usize) -> io::Result<()> {
        if depth == 0 {
            return Err(too_large());
        }
        for entry in Dir::read_from(source)? {
            if self.watch.strong_count() == 0 {
                return Err(io::ErrorKind::Interrupted.into());
            }
            let entry = entry?;
            let name = OsStr::from_bytes(entry.file_name().to_bytes());
            self.entries = self.entries.checked_sub(1).ok_or_else(too_large)?;
            if excluded(name) {
                continue;
            }
            // O_PATH pins the inode without opening a device or waiting
            // on a named pipe. Reopen only that inode after classification.
            let handle = match openat2(
                source,
                name,
                OFlags::PATH | OFlags::CLOEXEC | OFlags::NOFOLLOW,
                Mode::empty(),
                ResolveFlags::BENEATH | ResolveFlags::NO_XDEV | ResolveFlags::NO_SYMLINKS,
            ) {
                Ok(fd) => File::from(fd),
                Err(rustix::io::Errno::XDEV | rustix::io::Errno::LOOP) => continue,
                Err(err) => return Err(err.into()),
            };
            let metadata = handle.metadata()?;
            let target = dest.join(name);
            if metadata.is_dir() {
                fs::create_dir(&target)?;
                self.copy_dir(&File::open(fd_path(&handle))?, &target, depth - 1)?;
                continue;
            }
            if !metadata.is_file() || metadata.nlink() != 1 {
                continue;
            }
            if metadata.len() > self.bytes {
                return Err(too_large());
            }
            let mut reader = File::open(fd_path(&handle))?.take(self.bytes + 1);
            let mut output = File::create_new(target)?;
            let copied = io::copy(&mut reader, &mut output)?;
            self.bytes = self.bytes.checked_sub(copied).ok_or_else(too_large)?;
            if metadata.mode() & 0o100 != 0 {
                output.set_permissions(fs::Permissions::from_mode(0o700))?;
            }
        }
        Ok(())
    }
}
