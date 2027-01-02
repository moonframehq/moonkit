//! A session's files, and the checks that they are private.
use {
    crate::{
        Error, Result,
        disk::{Disk, Step},
    },
    std::{
        ffi::OsString,
        fs::{self, File, OpenOptions, TryLockError},
        io,
        path::{Path, PathBuf},
    },
};

#[derive(Clone)]
pub(crate) struct Files {
    pub(crate) directory: PathBuf,
    pub(crate) database: PathBuf,
    /// SQLite's rollback journal. Exists only while an empty database is
    /// switched to write-ahead logging.
    pub(crate) rollback: PathBuf,
    pub(crate) log: PathBuf,
    pub(crate) shared_memory: PathBuf,
    pub(crate) lock: PathBuf,
    pub(crate) marker: PathBuf,
    pub(crate) staged_marker: PathBuf,
    /// A directory, created with the first content.
    pub(crate) content: PathBuf,
}

impl Files {
    /// Create the session's directory, and those it is in, when missing.
    ///
    /// Their names are on the disk once this returns. Otherwise a power cut
    /// could take the whole session away, its marker included, and nothing
    /// would tell that it ever was.
    pub(crate) fn prepare(path: &Path, disk: &mut Disk) -> Result<Self> {
        let directory = parent(path)?;
        let root = parent(directory)?;
        create_above(root, disk)?;
        ensure_directory(root)?;
        disk.run(Step::ParentDirectory, || sync_above(root))?;
        ensure_directory(directory)?;
        // Ours, so unlike those above it can always be synced.
        disk.run(Step::ParentDirectory, || sync_directory(root))?;
        Self::existing(path)?.ok_or_else(|| Error::NotSetUp {
            path: directory.into(),
        })
    }

    /// Create nothing. `None` without the session's directory.
    pub(crate) fn existing(path: &Path) -> Result<Option<Self>> {
        let directory = parent(path)?;
        let Some(name) = path.file_name() else {
            return Err(Error::InvalidPath { path: path.into() });
        };
        if !directory_exists(directory)? {
            return Ok(None);
        }
        // SQLite is told to refuse links anywhere in the path. Only the
        // directory itself matters: a linked home directory is fine.
        let directory = directory.canonicalize().map_err(at(directory))?;
        let beside = |suffix: &str| {
            let mut name = OsString::from(name);
            name.push(suffix);
            directory.join(name)
        };
        let files = Self {
            database: beside(""),
            rollback: beside("-journal"),
            log: beside("-wal"),
            shared_memory: beside("-shm"),
            lock: beside(".lock"),
            marker: beside(".marker"),
            staged_marker: beside(".marker.new"),
            content: beside(".content"),
            directory,
        };
        for path in [
            &files.database,
            &files.rollback,
            &files.log,
            &files.shared_memory,
            &files.lock,
            &files.marker,
            &files.staged_marker,
        ] {
            length(path)?;
        }
        Ok(Some(files))
    }

    pub(crate) fn sync_directory(&self) -> Result<()> {
        sync_directory(&self.directory)
    }

    /// Sync SQLite's log through a descriptor of our own. SQLite keeps no lock
    /// on this file, so closing it is safe, unlike for the database.
    pub(crate) fn sync_log(&self) -> Result<()> {
        sync_file(&self.log)
    }
}

pub(crate) fn sync_directory(path: &Path) -> Result<()> {
    // Windows cannot sync a directory, and journals its entries itself.
    #[cfg(unix)]
    File::open(path)
        .and_then(|directory| directory.sync_all())
        .map_err(at(path))?;
    #[cfg(not(unix))]
    let _ = path;
    Ok(())
}

pub(crate) fn sync_file(path: &Path) -> Result<()> {
    // Windows syncs only files opened for writing.
    let file = options().read(true).write(true).open(path);
    let file = verified(path, file.map_err(at(path))?)?;
    file.sync_all().map_err(at(path))
}

/// Create what is missing above `root`, from the top. Each name is synced
/// before the next is made, so a crash leaves at most the last one unsynced.
fn create_above(root: &Path, disk: &mut Disk) -> Result<()> {
    let mut missing = Vec::new();
    let above = root.ancestors().skip(1);
    for path in above.take_while(|path| !path.as_os_str().is_empty()) {
        if path.try_exists().map_err(at(path))? {
            if !missing.is_empty() {
                disk.run(Step::ParentDirectory, || sync_above(path))?;
            }
            break;
        }
        missing.push(path);
    }
    for path in missing.into_iter().rev() {
        match fs::create_dir(path) {
            Ok(()) => {},
            // Another process was faster, or the path goes through `..`.
            Err(_) if path.is_dir() => {},
            Err(error) => return Err(at(path)(error)),
        }
        disk.run(Step::ParentDirectory, || sync_above(path))?;
    }
    Ok(())
}

/// Sync the name of a directory that may have been there before. Above it can
/// lie directories that we may not read, or that cannot be synced, such as an
/// automounter's. Whoever made those has to keep them.
fn sync_above(path: &Path) -> Result<()> {
    let Ok(above) = parent(path) else {
        return Ok(());
    };
    match sync_directory(above) {
        Err(Error::Io { source, .. })
            if matches!(
                source.kind(),
                io::ErrorKind::PermissionDenied
                    | io::ErrorKind::InvalidInput
                    | io::ErrorKind::Unsupported
            ) =>
        {
            Ok(())
        },
        synced => synced,
    }
}

/// Create a private directory, or check the one there is.
pub(crate) fn ensure_directory(path: &Path) -> Result<()> {
    match create_directory(path) {
        Ok(()) => {},
        Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {},
        Err(error) => return Err(at(path)(error)),
    }
    directory_exists(path).map(drop)
}

pub(crate) fn directory_exists(path: &Path) -> Result<bool> {
    let Some(metadata) = metadata(path)? else {
        return Ok(false);
    };
    if !metadata.is_dir() || !private(&metadata) {
        return Err(Error::NotPrivate { path: path.into() });
    }
    Ok(true)
}

/// The length of a private file, or `None` when it does not exist. Reads only
/// its metadata: see [`Files::sync_log`] about descriptors.
pub(crate) fn length(path: &Path) -> Result<Option<u64>> {
    let Some(metadata) = metadata(path)? else {
        return Ok(None);
    };
    verify_file(path, &metadata)?;
    Ok(Some(metadata.len()))
}

/// Options that neither follow a symlink nor let others read a new file.
#[cfg(unix)]
pub(crate) fn options() -> OpenOptions {
    use std::os::unix::fs::OpenOptionsExt;
    let mut options = OpenOptions::new();
    options
        .mode(0o600)
        .custom_flags(rustix::fs::OFlags::NOFOLLOW.bits().cast_signed());
    options
}

/// Options that open a symlink itself, which [`verified`] then refuses. Windows
/// has none that fail on one.
#[cfg(windows)]
pub(crate) fn options() -> OpenOptions {
    use std::os::windows::fs::OpenOptionsExt;
    const FILE_FLAG_OPEN_REPARSE_POINT: u32 = 0x0020_0000;
    let mut options = OpenOptions::new();
    options.custom_flags(FILE_FLAG_OPEN_REPARSE_POINT);
    options
}

#[cfg(not(any(unix, windows)))]
pub(crate) fn options() -> OpenOptions {
    OpenOptions::new()
}

pub(crate) fn create(path: &Path) -> Result<File> {
    options()
        .write(true)
        .create_new(true)
        .open(path)
        .map_err(at(path))
}

/// Open a private file for reading. `None` if it does not exist.
pub(crate) fn open(path: &Path) -> Result<Option<File>> {
    let file = match options().read(true).open(path) {
        Ok(file) => file,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(at(path)(error)),
    };
    verified(path, file).map(Some)
}

/// Remove a file if it exists.
pub(crate) fn remove(path: &Path) -> Result<()> {
    match fs::remove_file(path) {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(at(path)(error)),
    }
}

/// Attach a path to an I/O error.
pub(crate) fn at(path: &Path) -> impl Fn(io::Error) -> Error {
    move |source| Error::Io {
        path: path.into(),
        source,
    }
}

/// The writer's lock. The file stays, since removing it would let two writers
/// lock two different files of that name.
pub(crate) struct Lock(File);

impl Lock {
    pub(crate) fn acquire(path: &Path) -> Result<Self> {
        let file = options()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(path)
            .map_err(at(path))?;
        let file = verified(path, file)?;
        match file.try_lock() {
            Ok(()) => Ok(Self(file)),
            Err(TryLockError::WouldBlock) => Err(Error::WriterActive { path: path.into() }),
            Err(TryLockError::Error(source)) => Err(at(path)(source)),
        }
    }
}

impl Drop for Lock {
    // A process forked at the wrong moment shares the descriptor, so closing
    // ours might not release the lock.
    fn drop(&mut self) {
        let _ = self.0.unlock();
    }
}

fn parent(path: &Path) -> Result<&Path> {
    match path.parent() {
        None => Err(Error::InvalidPath { path: path.into() }),
        Some(parent) if parent.as_os_str().is_empty() => Ok(Path::new(".")),
        Some(parent) => Ok(parent),
    }
}

fn metadata(path: &Path) -> Result<Option<fs::Metadata>> {
    match fs::symlink_metadata(path) {
        Ok(metadata) => Ok(Some(metadata)),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(at(path)(error)),
    }
}

/// Check the file that was opened, which a check by name could miss.
fn verified(path: &Path, file: File) -> Result<File> {
    verify_file(path, &file.metadata().map_err(at(path))?)?;
    Ok(file)
}

fn verify_file(path: &Path, metadata: &fs::Metadata) -> Result<()> {
    if !metadata.is_file() || !private(metadata) || !single(metadata) {
        return Err(Error::NotPrivate { path: path.into() });
    }
    Ok(())
}

#[cfg(unix)]
fn private(metadata: &fs::Metadata) -> bool {
    use std::os::unix::fs::MetadataExt;
    metadata.uid() == rustix::process::geteuid().as_raw() && metadata.mode() & 0o077 == 0
}

/// Not checked: Windows keeps a user's profile private by inheritance. The
/// crate's documentation tells apps to keep sessions there.
#[cfg(not(unix))]
fn private(_: &fs::Metadata) -> bool {
    true
}

#[cfg(unix)]
fn single(metadata: &fs::Metadata) -> bool {
    use std::os::unix::fs::MetadataExt;
    metadata.nlink() == 1
}

#[cfg(not(unix))]
fn single(_: &fs::Metadata) -> bool {
    true
}

#[cfg(unix)]
fn create_directory(path: &Path) -> io::Result<()> {
    use std::os::unix::fs::DirBuilderExt;
    fs::DirBuilder::new().mode(0o700).create(path)
}

#[cfg(not(unix))]
fn create_directory(path: &Path) -> io::Result<()> {
    fs::create_dir(path)
}
