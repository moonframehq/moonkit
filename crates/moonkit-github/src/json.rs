use {
    crate::{Cache, Error, Result, Store, cache::MAX_BYTES, store::private_options},
    std::{
        fs::{self, File},
        io::{ErrorKind, Read, Write},
        path::{Path, PathBuf},
    },
    tempfile::NamedTempFile,
};

/// A private directory containing `github.json` and a stable lock file. Use
/// a local filesystem supporting file locks and atomic rename.
pub struct JsonStore(PathBuf);

impl JsonStore {
    /// Creates the directory if necessary. Existing directories must already
    /// be private to the app.
    pub fn open(directory: impl AsRef<Path>) -> Result<Self> {
        let path = directory.as_ref();
        let mut builder = fs::DirBuilder::new();
        builder.recursive(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::DirBuilderExt;
            builder.mode(0o700);
        }
        builder.create(path)?;
        Ok(Self(path.canonicalize()?))
    }

    fn load(path: &Path) -> Result<Cache> {
        let file = match File::open(path) {
            Ok(file) => file,
            Err(e) if e.kind() == ErrorKind::NotFound => return Ok(Cache::default()),
            Err(e) => return Err(e.into()),
        };
        let mut bytes = Vec::new();
        file.take(MAX_BYTES as u64 + 1).read_to_end(&mut bytes)?;
        Cache::decode(&bytes)
    }
}

impl Store for JsonStore {
    type Error = Error;

    fn transaction<T>(&self, change: impl FnOnce(&mut Cache) -> Result<T>) -> Result<T> {
        // Lock the sibling. The destination inode changes at every commit.
        let lock = private_options()
            .create(true)
            .open(self.0.join("github.lock"))?;
        lock.lock()?;
        let path = self.0.join("github.json");
        let original = Self::load(&path)?;
        let mut next = original.clone();
        let result = change(&mut next)?;
        if original != next {
            #[cfg(unix)]
            let directory = File::open(&self.0)?;
            let mut file = NamedTempFile::new_in(&self.0)?;
            file.write_all(&next.encode()?)?;
            file.as_file().sync_all()?;
            file.persist(path).map_err(|e| e.error)?;
            #[cfg(unix)]
            directory.sync_all().map_err(Error::Committed)?;
        }
        Ok(result)
    }
}
