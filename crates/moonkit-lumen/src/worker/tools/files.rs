//! Resolve one component at a time, pinning the parent directory for the
//! entire operation. No recursive walk uses an ambient path.

use std::{
    io::{self, Read},
    path::{Component, Path},
};

use {
    cap_std::fs::{Dir, File, Metadata, MetadataExt},
    serde_json::{Value, json},
};

use super::{LIMIT, invalid, number};

pub(super) const MAX_FILE: usize = 5 * 1024 * 1024;
pub(super) const MAX_LINES: usize = 2_000;
pub(super) const MAX_PATH: usize = 4096;

// The session hands us a canonical path. Do not accept a symlink
// substituted for that path between an approval and a tool call.
#[cfg(target_os = "linux")]
pub(super) fn open_root(path: &Path) -> io::Result<Dir> {
    use rustix::fs::{CWD, Mode, OFlags, ResolveFlags, openat2};
    let flags = OFlags::RDONLY | OFlags::DIRECTORY | OFlags::CLOEXEC;
    Ok(Dir::from(openat2(
        CWD,
        path,
        flags,
        Mode::empty(),
        ResolveFlags::NO_SYMLINKS,
    )?))
}

#[cfg(all(unix, not(target_os = "linux")))]
pub(super) fn open_root(path: &Path) -> io::Result<Dir> {
    use rustix::fs::{Mode, OFlags, open};
    // A path-only handle permits rename but cannot sync the directory.
    let flags = OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC;
    Ok(Dir::from(open(path, flags, Mode::empty())?))
}

#[cfg(not(unix))]
pub(super) fn open_root(path: &Path) -> io::Result<Dir> {
    if !std::fs::symlink_metadata(path)?.is_dir() {
        return Err(denied());
    }
    Dir::open_ambient_dir(path, cap_std::ambient_authority())
}

#[cfg(unix)]
fn open_child(
    dir: &Dir,
    name: &Path,
    flags: rustix::fs::OFlags,
) -> io::Result<std::os::fd::OwnedFd> {
    use rustix::fs::Mode;
    #[cfg(target_os = "linux")]
    {
        use rustix::fs::{ResolveFlags, openat2};
        let resolve = ResolveFlags::BENEATH | ResolveFlags::NO_XDEV | ResolveFlags::NO_SYMLINKS;
        Ok(openat2(dir, name, flags, Mode::empty(), resolve)?)
    }
    #[cfg(not(target_os = "linux"))]
    {
        Ok(rustix::fs::openat(dir, name, flags, Mode::empty())?)
    }
}

fn denied() -> io::Error {
    io::Error::new(
        io::ErrorKind::PermissionDenied,
        "Protected workspace path or permissions",
    )
}

pub(super) fn validate(path: &Path) -> io::Result<()> {
    let raw = path.to_str().ok_or_else(invalid)?;
    if raw.is_empty()
        || raw.len() > MAX_PATH
        || raw.contains(char::is_control)
        || path.components().count() > 64
    {
        return Err(invalid());
    }
    for component in path.components() {
        let name = match component {
            Component::CurDir => continue,
            Component::Normal(name) => name.to_str().ok_or_else(invalid)?,
            Component::Prefix(_) | Component::RootDir | Component::ParentDir => {
                return Err(denied());
            },
        };
        #[cfg(windows)]
        if name.contains(':') || name.ends_with([' ', '.']) {
            return Err(denied());
        }
        let lower = name.to_ascii_lowercase();
        if matches!(
            lower.as_str(),
            ".git"
                | ".ssh"
                | ".gnupg"
                | ".aws"
                | ".kube"
                | ".moltis"
                | ".sheprd"
                | ".env"
                | ".netrc"
                | ".git-credentials"
                | ".npmrc"
        ) || lower.starts_with(".moltis-")
            || lower.starts_with(".env.") && lower != ".env.example"
        {
            return Err(denied());
        }
    }
    Ok(())
}

pub(super) fn permitted(meta: &Metadata, write: bool) -> io::Result<()> {
    if write && meta.permissions().readonly() {
        return Err(denied());
    }
    #[cfg(unix)]
    {
        // Also enforce mode bits when a privileged host could bypass them.
        if meta.mode() & 0o444 == 0
            || (meta.is_dir() && meta.mode() & 0o111 == 0)
            || (meta.is_file() && meta.nlink() != 1)
            || (write && meta.mode() & 0o6000 != 0)
        {
            return Err(denied());
        }
    }
    #[cfg(windows)]
    if meta.file_attributes() & 0x400 != 0 {
        // FILE_ATTRIBUTE_REPARSE_POINT includes junctions.
        return Err(denied());
    }
    Ok(())
}

pub(super) fn directory(root: &Dir, path: &Path) -> io::Result<Dir> {
    validate(path)?;
    let mut dir = root.try_clone()?;
    permitted(&dir.dir_metadata()?, false)?;
    for component in path.components() {
        let Component::Normal(name) = component else {
            continue;
        };
        #[cfg(unix)]
        {
            use rustix::fs::OFlags;
            let flags = OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC;
            dir = Dir::from(open_child(&dir, Path::new(name), flags)?);
        }
        #[cfg(windows)]
        {
            permitted(&dir.symlink_metadata(name)?, false)?;
            dir = dir.open_dir(name)?;
        }
        permitted(&dir.dir_metadata()?, false)?;
    }
    Ok(dir)
}

pub(super) fn parent<'a>(root: &Dir, path: &'a Path, write: bool) -> io::Result<(Dir, &'a Path)> {
    validate(path)?;
    // Path::file_name normalizes trailing slashes and "/." even though
    // the caller asked for a directory. Never mutate a different target.
    let name = Path::new(path.file_name().ok_or_else(invalid)?);
    if !path
        .as_os_str()
        .as_encoded_bytes()
        .ends_with(name.as_os_str().as_encoded_bytes())
    {
        return Err(invalid());
    }
    let parent = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    let dir = directory(root, parent)?;
    if write && dir.dir_metadata()?.permissions().readonly() {
        return Err(denied());
    }
    Ok((dir, name))
}

// A basename is required here: openat(O_NOFOLLOW) only protects the final
// component. Callers pass the result of parent() or a directory entry.
pub(super) fn open(dir: &Dir, name: &Path, write: bool) -> io::Result<File> {
    if name.file_name() != Some(name.as_os_str()) {
        return Err(invalid());
    }
    let meta = dir.symlink_metadata(name)?;
    if !meta.is_file() {
        return Err(denied());
    }
    permitted(&meta, write)?;
    #[cfg(unix)]
    let file = {
        use rustix::fs::OFlags;
        let access = if write {
            OFlags::RDWR
        } else {
            OFlags::RDONLY
        };
        let flags = access | OFlags::CLOEXEC | OFlags::NOFOLLOW | OFlags::NONBLOCK | OFlags::NOCTTY;
        File::from(open_child(dir, name, flags)?)
    };
    #[cfg(windows)]
    let file = {
        use cap_std::fs::{OpenOptions, OpenOptionsExt};
        let mut options = OpenOptions::new();
        options.read(true).write(write);
        if write {
            // Reserve the original file against competing writers until
            // publication. Readers and the atomic rename still need access.
            const FILE_SHARE_READ: u32 = 1;
            const FILE_SHARE_DELETE: u32 = 4;
            options.share_mode(FILE_SHARE_READ | FILE_SHARE_DELETE);
        }
        dir.open_with(name, &options)?
    };
    let actual = file.metadata()?;
    if !actual.is_file() {
        return Err(denied());
    }
    permitted(&actual, write)?;
    Ok(file)
}

pub(super) fn text(file: &File, max: usize) -> io::Result<String> {
    let len = file.metadata()?.len();
    if len > max as u64 {
        return Err(too_large(max));
    }
    let mut bytes = Vec::with_capacity(len as usize);
    file.take(max as u64 + 1).read_to_end(&mut bytes)?;
    if bytes.len() > max {
        return Err(too_large(max));
    }
    if bytes.contains(&0) {
        return Err(io::Error::new(io::ErrorKind::InvalidData, "Binary file"));
    }
    String::from_utf8(bytes)
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "Expected UTF-8 text"))
}

fn too_large(max: usize) -> io::Error {
    let message = if max == LIMIT {
        "File exceeds 48 KiB. Specify a line offset and limit"
    } else {
        "File exceeds the workspace tool size limit"
    };
    io::Error::new(io::ErrorKind::FileTooLarge, message)
}

pub(super) fn read(root: &Dir, path: &Path, args: &Value) -> io::Result<Value> {
    let (dir, name) = parent(root, path, false)?;
    let file = open(&dir, name, false)?;
    if args["offset"].is_null() && args["limit"].is_null() {
        return Ok(text(&file, LIMIT)?.into());
    }
    let offset = number(&args["offset"], 1, 1..=MAX_FILE + 1)?;
    let limit = number(&args["limit"], MAX_LINES, 1..=MAX_LINES)?;
    let data = text(&file, MAX_FILE)?;
    let mut lines = data.split_inclusive('\n').skip(offset - 1).peekable();
    let mut content = String::new();
    let mut count = 0;
    let mut clipped = false;
    let mut truncated = false;
    while count < limit {
        let Some(line) = lines.next() else {
            break;
        };
        let room = LIMIT - content.len();
        if line.len() > room {
            truncated = true;
            // Keep a complete last line wherever possible so callers can
            // continue at offset + lines_read without skipping text.
            if count == 0 {
                content.push_str(&line[..line.floor_char_boundary(room)]);
                clipped = true;
            }
            break;
        }
        content.push_str(line);
        count += 1;
    }
    truncated |= lines.peek().is_some();
    Ok(
        json!({"content":content,"offset":offset,"lines_read":count,"truncated":truncated,"line_clipped":clipped}),
    )
}

pub(super) fn list(root: &Dir, path: &Path) -> io::Result<Value> {
    let mut names = Vec::new();
    let mut remaining = LIMIT - 32;
    for (index, entry) in directory(root, path)?.entries()?.enumerate() {
        if index == 512 {
            names.push("[listing truncated]".to_owned());
            break;
        }
        let entry = entry?;
        let name = entry.file_name();
        let kind = entry.file_type()?;
        if validate(Path::new(&name)).is_err() || !(kind.is_dir() || kind.is_file()) {
            continue;
        }
        let name = name.to_string_lossy().into_owned();
        let size = json!(name).to_string().len() + 1;
        if size > remaining {
            names.push("[listing truncated]".to_owned());
            break;
        }
        remaining -= size;
        names.push(name);
    }
    names.sort_unstable();
    Ok(json!(names))
}
