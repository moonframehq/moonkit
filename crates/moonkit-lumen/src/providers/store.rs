//! One private settings document per application. A credential belongs to a
//! single immutable destination and generation. Never put its bytes in JSON.

use {
    crate::{
        platform as local_path, private_file,
        protocol::{EVENT_LIMIT, VERSION},
        providers::credentials::{self as credentials, Store},
    },
    moonkit_provider_setup::CancellationToken,
    secrecy::{ExposeSecret, SecretString},
    sha2::{Digest, Sha256},
    std::{
        fs::{File, TryLockError},
        io::{self, Read, Write},
        path::{Path, PathBuf},
        time::Duration,
    },
    tempfile::NamedTempFile,
};

use super::{
    error::{Error, Result},
    settings::{Account, Settings},
};

#[cfg(all(test, unix))]
mod tests;

#[cfg(unix)]
fn sync_settings(dir: &Path, _published: &File) -> io::Result<()> {
    File::open(dir)?.sync_all()
}

#[cfg(not(unix))]
fn sync_settings(_dir: &Path, published: &File) -> io::Result<()> {
    // Windows has no POSIX directory fsync. Flush the handle after the move.
    published.sync_all()
}

const LOCK_WAIT: Duration = Duration::from_secs(40);

#[derive(Clone)]
pub(super) struct Host {
    pub(super) profile: String,
    pub(super) dir: PathBuf,
    pub(super) store: Store,
}

impl Host {
    pub(super) fn new(profile: &str) -> Result<Self> {
        if !matches!(profile, "sheprd" | "simple") {
            return Err(Error::Invalid);
        }
        Ok(Self {
            dir: local_path::config_dir()?.join("providers").join(profile),
            profile: profile.into(),
            store: Store::Application,
        })
    }

    pub(super) fn read_settings(&self) -> Result<Option<Vec<u8>>> {
        let path = self.dir.join("settings.json");
        if !private_file::check_existing(&path)? {
            return Ok(None);
        }
        let mut bytes = Vec::new();
        File::open(path)?
            .take(EVENT_LIMIT as u64 + 1)
            .read_to_end(&mut bytes)?;
        if bytes.len() > EVENT_LIMIT {
            return Err(Error::TooLarge);
        }
        Ok(Some(bytes))
    }

    pub(super) fn load(&self) -> Result<Settings> {
        let Some(bytes) = self.read_settings()? else {
            return Ok(Settings::default());
        };
        let mut state = self.decode(&bytes)?;
        state.restore_legacy_limits(self);
        state.expire_limits(super::limits::now_ms());
        Ok(state)
    }

    pub(super) fn decode(&self, bytes: &[u8]) -> Result<Settings> {
        let mut state: Settings = serde_json::from_slice(bytes)?;
        if state.version != VERSION {
            return Err(Error::Protocol);
        }
        state.policy = super::Policy(Sha256::digest(bytes).into());
        state.validate_local()?;
        state.validate_routes()?;
        state.clear_stale_auxiliary(&self.profile);
        Ok(state)
    }

    // A refresh response can invalidate the old secret. Its blocking owner
    // must finish even if the initiating turn or async runtime shuts down.
    pub(super) fn rotation_settings_lock(&self) -> Result<private_file::Lock> {
        let path = self.dir.join("settings.lock");
        private_file::prepare(&path)?;
        let file = File::options().read(true).write(true).open(path)?;
        let start = std::time::Instant::now();
        loop {
            match file.try_lock() {
                Ok(()) => return Ok(private_file::Lock::acquired(file)),
                Err(TryLockError::Error(error)) => return Err(error.into()),
                Err(TryLockError::WouldBlock) if start.elapsed() >= LOCK_WAIT => {
                    return Err(Error::Timeout);
                },
                Err(TryLockError::WouldBlock) => std::thread::sleep(Duration::from_millis(25)),
            }
        }
    }

    pub(super) async fn lock(
        &self,
        name: &str,
        cancel: &CancellationToken,
    ) -> Result<private_file::Lock> {
        let path = self.dir.join(name);
        let acquire = async {
            let file = tokio::task::spawn_blocking(move || -> Result<_> {
                private_file::prepare(&path)?;
                Ok(File::options().read(true).write(true).open(path)?)
            })
            .await??;
            loop {
                match file.try_lock() {
                    Ok(()) => return Ok(private_file::Lock::acquired(file)),
                    Err(TryLockError::WouldBlock) => {
                        tokio::time::sleep(Duration::from_millis(25)).await;
                    },
                    Err(TryLockError::Error(error)) => return Err(error.into()),
                }
            }
        };
        tokio::select! {
            biased;
            () = cancel.cancelled() => Err(Error::Cancelled),
            () = tokio::time::sleep(LOCK_WAIT) => Err(Error::Timeout),
            result = acquire => result,
        }
    }

    /// Only serialize the compare-and-swap and keyring update. Validation,
    /// login and discovery may take minutes and must run before this lock.
    pub(super) async fn commit(
        &self,
        mut next: Settings,
        secret: Option<(String, SecretString)>,
        cancel: &CancellationToken,
    ) -> Result<Settings> {
        next.availability.configuration_changed();
        self.commit_with(move |_| Ok(next), secret, cancel).await
    }

    pub(super) async fn commit_probes(
        &self,
        batch: super::availability::Batch,
        cancel: &CancellationToken,
    ) -> Result<Settings> {
        self.commit_with(
            move |host| {
                let mut latest = host.load()?;
                latest.apply_probes(batch, super::limits::now_ms())?;
                Ok(latest)
            },
            None,
            cancel,
        )
        .await
    }

    async fn commit_with(
        &self,
        prepare: impl FnOnce(&Host) -> Result<Settings> + Send + 'static,
        secret: Option<(String, SecretString)>,
        cancel: &CancellationToken,
    ) -> Result<Settings> {
        let lock = self.lock("settings.lock", cancel).await?;
        let host = self.clone();
        // Dropping a blocking task's JoinHandle will not stop it. Cancel
        // its publication if its helper times out or the caller goes away.
        let pending = cancel.child_token();
        let _on_drop = pending.clone().drop_guard();
        tokio::task::spawn_blocking(move || {
            let _lock = lock;
            let mut next = prepare(&host)?;
            host.publish(&mut next, secret, &pending, sync_settings)?;
            Ok(next)
        })
        .await?
    }

    fn publish(
        &self,
        next: &mut Settings,
        secret: Option<(String, SecretString)>,
        cancel: &CancellationToken,
        sync: impl FnOnce(&Path, &File) -> io::Result<()>,
    ) -> Result<()> {
        if cancel.is_cancelled() {
            return Err(Error::Cancelled);
        }
        let old = self.load()?;
        old.check(next.revision)?;
        next.clear_stale_auxiliary(&self.profile);
        next.expire_limits(super::limits::now_ms());
        next.revision = next.revision.checked_add(1).ok_or(Error::Invalid)?;
        let bytes = serde_json::to_vec(next)?;
        let mut preview = next.snapshot(&self.profile);
        preview.imports = super::imports::options();
        if bytes.len() > EVENT_LIMIT || serde_json::to_vec(&preview)?.len() > EVENT_LIMIT - 128 {
            return Err(Error::TooLarge);
        }
        let mut file = NamedTempFile::new_in(&self.dir)?;
        file.write_all(&bytes)?;
        file.as_file().sync_all()?;
        let new = if let Some((id, value)) = secret {
            let account = next.account(&id)?;
            // Draft writes always use a fresh generation. Rollback must
            // never delete or overwrite an existing working credential.
            if account.slot.is_none() || old.accounts.iter().any(|a| a.slot == account.slot) {
                return Err(Error::Invalid);
            }
            if cancel.is_cancelled() {
                return Err(Error::Cancelled);
            }
            self.save_secret(account, Some(&value))?;
            Some(account)
        } else {
            None
        };
        if cancel.is_cancelled() {
            if let Some(account) = new {
                self.save_secret(account, None)?;
            }
            return Err(Error::Cancelled);
        }
        let published = file
            .persist(self.dir.join("settings.json"))
            .inspect_err(|_| {
                if let Some(account) = new {
                    let _ = self.save_secret(account, None);
                }
            })?;
        // After the rename either generation might survive a power loss.
        // On sync failure leave both credentials intact, including the new one.
        sync(&self.dir, &published).map_err(Error::Sync)?;
        for account in old.accounts.iter().filter(|a| a.slot.is_some()) {
            if next.accounts.iter().any(|a| a.slot == account.slot) {
                continue;
            }
            self.store
                .save(&self.dir, &self.address(account)?, None)
                .map_err(Error::Cleanup)?;
        }
        Ok(())
    }

    fn address(&self, account: &Account) -> Result<String> {
        let p = &account.provider;
        let slot = account.slot.ok_or(Error::NeedsKey)?;
        let scope = serde_json::to_vec(&(
            &self.profile,
            &p.id,
            &p.kind,
            &p.endpoint,
            slot,
            account.oauth,
        ))?;
        use std::fmt::Write as _;
        let mut name = String::with_capacity(64);
        for byte in Sha256::digest(scope) {
            let _ = write!(name, "{byte:02x}");
        }
        Ok(name)
    }

    pub(super) fn read_secret(&self, account: &Account) -> Result<SecretString> {
        let value = self
            .store
            .read(&self.dir, &self.address(account)?)?
            .ok_or(Error::NeedsKey)?;
        validate(&value)?;
        Ok(value)
    }

    pub(super) fn save_secret(
        &self,
        account: &Account,
        value: Option<&SecretString>,
    ) -> Result<()> {
        if let Some(value) = value {
            validate(value)?;
        }
        self.store.save(&self.dir, &self.address(account)?, value)?;
        Ok(())
    }
}

fn validate(value: &SecretString) -> Result<()> {
    let raw = value.expose_secret();
    if raw.trim().is_empty() || raw.len() > credentials::LIMIT || raw.chars().any(char::is_control)
    {
        return Err(Error::Invalid);
    }
    Ok(())
}
