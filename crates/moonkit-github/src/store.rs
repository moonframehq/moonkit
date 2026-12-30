use {
    crate::{Cache, Result},
    std::sync::{Mutex, PoisonError},
};

/// A serialized read-modify-write on one cache. Call the closure exactly once
/// after loading the latest committed state. On success commit atomically,
/// on error roll back. Exclude concurrent writers across all handles, even
/// in other processes sharing a file. Never hold this transaction over I/O
/// to GitHub or a peer. The app can wrap crate errors in its own error type.
pub trait Store {
    type Error;

    fn transaction<T>(
        &self,
        change: impl FnOnce(&mut Cache) -> Result<T>,
    ) -> Result<T, Self::Error>;
}

/// The same transaction contract as [`Store`] for async databases. Only the
/// database operations are async. The change itself is synchronous.
#[cfg(feature = "async")]
#[async_trait::async_trait]
pub trait AsyncStore: Send + Sync {
    type Error;

    async fn transaction_async<T: Send>(
        &self,
        change: impl for<'a> FnOnce(&'a mut Cache) -> Result<T> + Send,
    ) -> Result<T, Self::Error>;
}

/// Shared in memory. Cloning a transaction shares unchanged pull request data.
#[derive(Default)]
pub struct MemoryStore(Mutex<Cache>);

impl Store for MemoryStore {
    type Error = crate::Error;

    fn transaction<T>(&self, change: impl FnOnce(&mut Cache) -> Result<T>) -> Result<T> {
        let mut guard = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        let mut next = guard.clone();
        let value = change(&mut next)?;
        *guard = next;
        Ok(value)
    }
}

#[cfg(feature = "async")]
#[async_trait::async_trait]
impl AsyncStore for MemoryStore {
    type Error = crate::Error;

    async fn transaction_async<T: Send>(
        &self,
        change: impl for<'a> FnOnce(&'a mut Cache) -> Result<T> + Send,
    ) -> Result<T> {
        self.transaction(change)
    }
}

#[cfg(any(feature = "json", feature = "sqlite"))]
pub(crate) fn private_file(path: &std::path::Path) -> Result<std::fs::File> {
    let mut options = std::fs::OpenOptions::new();
    options.read(true).write(true).create(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    Ok(options.open(path)?)
}
