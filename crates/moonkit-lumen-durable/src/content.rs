//! Attachment bytes, in private files named by their SHA-256.
use {
    crate::{
        Error, Result,
        files::{self, at},
    },
    moonkit_lumen::durable::{Content, ContentHasher, VerifiedReader},
    std::{
        collections::BTreeSet,
        fmt::Write as _,
        fs::{self, File},
        io::{self, Read, Write},
        path::{Path, PathBuf},
    },
    uuid::Uuid,
};

const STAGED: &str = "staged-";

/// Content being taken in, which [`SqliteWriter`](crate::SqliteWriter) turns
/// into stored content. Dropping it removes its file.
pub struct StagedContent {
    file: File,
    hasher: ContentHasher,
    /// `None` once the file was renamed.
    path: Option<PathBuf>,
}

impl StagedContent {
    /// Opening a session removes those an earlier writer left. That writer's
    /// copy can still be running, perhaps in another process, and removes its
    /// file once more when it ends. So no two ever share a name.
    pub(crate) fn create(directory: &Path) -> Result<Self> {
        files::ensure_directory(directory)?;
        let path = directory.join(format!("{STAGED}{}", Uuid::new_v4()));
        Ok(Self {
            file: files::create(&path)?,
            hasher: ContentHasher::default(),
            path: Some(path),
        })
    }

    /// Give the file its final name in `directory`. This replaces one of that
    /// name, which a hard reset may have left damaged.
    pub(crate) fn rename(mut self, directory: &Path) -> Result<Content> {
        let content = self.hasher.clone().finish();
        if let Some(path) = &self.path {
            let stored = directory.join(name(content.sha256()));
            fs::rename(path, &stored).map_err(at(&stored))?;
        }
        self.path = None;
        Ok(content)
    }
}

impl Write for StagedContent {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        let count = self.file.write(bytes)?;
        self.hasher.update(bytes.get(..count).unwrap_or_default());
        Ok(count)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.file.flush()
    }
}

impl Drop for StagedContent {
    fn drop(&mut self) {
        if let Some(path) = &self.path {
            let _ = fs::remove_file(path);
        }
    }
}

/// The file name of content with this digest.
pub(crate) fn name(sha256: [u8; 32]) -> String {
    sha256.iter().fold(String::new(), |mut name, byte| {
        let _ = write!(name, "{byte:02x}");
        name
    })
}

/// Whether content is there in full length. A hard reset can cut it short, and
/// it is then stored again. Reading it checks the bytes.
pub(crate) fn is_stored(directory: &Path, content: Content) -> Result<bool> {
    let length = files::length(&directory.join(name(content.sha256())))?;
    Ok(length == Some(content.len()))
}

pub(crate) fn read(directory: &Path, content: Content) -> Result<Option<Box<dyn Read + Send>>> {
    let file = files::open(&directory.join(name(content.sha256())))?;
    Ok(file.map(|file| Box::new(VerifiedReader::new(file, content)) as Box<dyn Read + Send>))
}

/// What to do with content that no submission names.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum Unnamed {
    /// The records that name it may be missing. Leave it until a person has
    /// looked.
    Keep,
    Remove,
}

/// Remove what was never finished and, if `unnamed` says so, content that
/// `named` does not list. Returns the content that stays. Leaves files of any
/// other name alone.
pub(crate) fn clean_up(
    directory: &Path,
    named: &BTreeSet<[u8; 32]>,
    unnamed: Unnamed,
) -> Result<BTreeSet<PathBuf>> {
    let mut kept = BTreeSet::new();
    if !files::directory_exists(directory)? {
        return Ok(kept);
    }
    let named: BTreeSet<String> = named.iter().map(|sha256| name(*sha256)).collect();
    for entry in fs::read_dir(directory).map_err(at(directory))? {
        let entry = entry.map_err(at(directory))?;
        let found = entry.file_name();
        let Some(found) = found.to_str() else {
            continue;
        };
        if found.starts_with(STAGED) {
            files::remove(&entry.path())?;
            continue;
        }
        if found.len() != 64 || !found.bytes().all(|byte| byte.is_ascii_hexdigit()) {
            continue;
        }
        if named.contains(found) || unnamed == Unnamed::Keep {
            kept.insert(entry.path());
            continue;
        }
        files::remove(&entry.path())?;
    }
    Ok(kept)
}

/// Sync stored content, then the names in its directory.
pub(crate) fn sync(directory: &Path, stored: &BTreeSet<PathBuf>) -> Result<(), Error> {
    if stored.is_empty() {
        return Ok(());
    }
    stored.iter().try_for_each(|path| files::sync_file(path))?;
    files::sync_directory(directory)
}
