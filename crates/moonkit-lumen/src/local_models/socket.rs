//! The launcher serializes cold starts until the child acknowledges bind.
//! A separate lifetime lease protects a live socket from stale-file cleanup.
use std::{
    fs::{self, File, TryLockError},
    io::{self, IsTerminal, Read, Write},
    os::unix::fs::{FileTypeExt, MetadataExt, PermissionsExt},
    path::{Path, PathBuf},
    process::{ExitCode, Stdio},
    time::Duration,
};

use {
    crate::{platform as local_path, private_file},
    sha2::{Digest, Sha256},
    tokio::{
        io::{AsyncReadExt, AsyncWriteExt},
        net::{UnixListener, UnixStream},
        process::Command,
        time::timeout,
    },
};

use super::{Error, Failure, Profile, Result, host};

struct Paths {
    dir: PathBuf,
    cache: PathBuf,
}

impl Paths {
    fn for_profile(profile: Profile) -> Result<Self> {
        let config = local_path::config_dir()?
            .join("providers")
            .join(profile.name());
        let state = local_path::state_dir()
            .filter(|path| path.is_absolute())
            .ok_or(Error::Protocol)?;
        Self::prepare(config, state, profile)
    }

    fn prepare(config: PathBuf, state: PathBuf, profile: Profile) -> Result<Self> {
        // Create the profile itself with the same privacy policy as the
        // settings store, even on a status request before its first write.
        private_file::prepare(&config.join("settings.lock"))?;
        let mut hash = Sha256::new();
        hash.update(config.as_os_str().as_encoded_bytes());
        hash.update([0]);
        hash.update(state.as_os_str().as_encoded_bytes());
        let key = base64::Engine::encode(
            &base64::engine::general_purpose::URL_SAFE_NO_PAD,
            hash.finalize(),
        );
        let cache = state
            .join("local-models")
            .join(profile.name())
            .join(&key[..24]);
        let mut dir = config.join(format!("native-{}", &key[..12]));
        // macOS sun_path has 104 bytes, including the trailing NUL.
        if dir.join("v1.sock").as_os_str().len() >= 104 {
            dir = Path::new("/tmp").join(format!(
                "sheprd-local-{}-{}",
                rustix::process::geteuid().as_raw(),
                &key[..32]
            ));
        }
        Ok(Self { dir, cache })
    }

    fn socket(&self) -> PathBuf {
        self.dir.join("v1.sock")
    }

    fn file(&self, name: &str) -> Result<File> {
        let path = self.dir.join(name);
        private_file::prepare(&path)?;
        Ok(File::options().read(true).write(true).open(path)?)
    }
}

fn same_user(socket: &UnixStream) -> bool {
    socket
        .peer_cred()
        .is_ok_and(|peer| peer.uid() == rustix::process::geteuid().as_raw())
}

async fn dial(path: &Path) -> Result<UnixStream> {
    let socket = UnixStream::connect(path).await?;
    if !same_user(&socket) {
        return Err(Failure::Invalid.into());
    }
    Ok(socket)
}

pub(super) async fn connect(profile: Profile) -> Result<UnixStream> {
    timeout(Duration::from_secs(15), start(profile))
        .await
        .map_err(|_| Failure::Timeout)?
}

// A blocking flock survives cancellation of spawn_blocking, which would
// leave short-lived settings helpers stuck in Tokio shutdown after timeout.
async fn acquire_start(lock: File) -> Result<File> {
    loop {
        match lock.try_lock() {
            Ok(()) => return Ok(lock),
            Err(TryLockError::WouldBlock) => tokio::time::sleep(Duration::from_millis(25)).await,
            Err(TryLockError::Error(error)) => return Err(error.into()),
        }
    }
}

async fn start(profile: Profile) -> Result<UnixStream> {
    let (paths, lock) = tokio::task::spawn_blocking(move || -> Result<_> {
        let paths = Paths::for_profile(profile)?;
        let lock = paths.file("start.lock")?;
        Ok((paths, lock))
    })
    .await??;
    let _launch = acquire_start(lock).await?;
    let path = paths.socket();
    match dial(&path).await {
        Err(Error::Io(error))
            if matches!(
                error.kind(),
                io::ErrorKind::NotFound | io::ErrorKind::ConnectionRefused
            ) => {},
        result => return result,
    }

    // Do not pass a chat's provider keys, tool settings, or working tree to
    // a long-lived process shared by subsequent chats.
    let mut command = Command::new(std::env::current_exe()?);
    command
        .arg("moltis-local-host")
        .current_dir("/")
        .process_group(0)
        .env_clear()
        .env("XDG_CONFIG_HOME", local_path::config_root()?)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    for key in ["HOME", "XDG_STATE_HOME"] {
        if let Some(value) = std::env::var_os(key) {
            command.env(key, value);
        }
    }
    let mut child = command.spawn()?;
    let mut input = child.stdin.take().ok_or(Error::Protocol)?;
    input.write_all(profile.name().as_bytes()).await?;
    drop(input);
    let mut ready = child.stdout.take().ok_or(Error::Protocol)?;
    if ready.read_u8().await? != 1 {
        return Err(Error::Protocol);
    }
    // The service must outlive this runtime. Tokio reaps detached children.
    drop(child);
    dial(&path).await
}

/// Run the profile-local inference service in the current runtime.
pub async fn run() -> ExitCode {
    if io::stdin().is_terminal() || io::stdout().is_terminal() {
        return ExitCode::FAILURE;
    }
    match launch().await {
        Ok(()) => ExitCode::SUCCESS,
        Err(_) => ExitCode::FAILURE,
    }
}

async fn launch() -> Result<()> {
    let mut input = String::new();
    io::stdin().take(8).read_to_string(&mut input)?;
    let profile = Profile::parse(&input)?;
    let paths = Paths::for_profile(profile)?;
    let lease = paths.file("service.lock")?;
    lease.try_lock().map_err(|_| Failure::Busy)?;
    let socket = paths.socket();
    match socket.symlink_metadata() {
        Ok(meta)
            if meta.file_type().is_socket()
                && meta.uid() == rustix::process::geteuid().as_raw() =>
        {
            fs::remove_file(&socket)?
        },
        Ok(_) => return Err(Error::Protocol),
        Err(error) if error.kind() == io::ErrorKind::NotFound => {},
        Err(error) => return Err(error.into()),
    }
    private_file::prepare(&paths.cache.join("cache.lock"))?;
    let result = async {
        let listener = UnixListener::bind(&socket)?;
        fs::set_permissions(&socket, fs::Permissions::from_mode(0o600))?;
        let service = host::Service::new(profile, &paths.cache).await?;
        io::stdout().write_all(&[1])?;
        io::stdout().flush()?;
        serve(listener, service).await
    }
    .await;
    let _ = fs::remove_file(socket);
    result
}

async fn serve(listener: UnixListener, service: host::Service) -> Result<()> {
    let mut clients = tokio::task::JoinSet::new();
    let mut empty = tokio::time::Instant::now();
    loop {
        let deadline = service.next_deadline().await?;
        // When no model is resident, allow a short grace period for the
        // next helper before returning all process resources to the OS.
        let exit = deadline.is_none() && clients.is_empty() && service.vacant().await?;
        tokio::select! {
            ready = listener.accept(), if clients.len() < 8 => {
                let (socket, _) = ready?;
                if same_user(&socket) {
                    let service = service.clone();
                    clients.spawn(async move { service.handle(socket).await });
                }
            }
            _ = clients.join_next(), if !clients.is_empty() => {
                empty = tokio::time::Instant::now();
            }
            () = service.changed() => {}
            () = tokio::time::sleep_until(empty + Duration::from_secs(60)), if exit => return Ok(()),
            () = tokio::time::sleep(deadline.unwrap_or_default()), if deadline.is_some() => {
                service.evict().await?;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn a_cancelled_launcher_never_keeps_the_next_start_waiting() -> anyhow::Result<()> {
        let root = tempfile::tempdir()?;
        let path = root.path().join("start.lock");
        let first = File::create(&path)?;
        first.lock()?;
        let mut pending = Box::pin(acquire_start(File::open(&path)?));
        assert!(futures_util::poll!(&mut pending).is_pending());
        drop(pending);
        drop(first);
        let mut next = std::pin::pin!(acquire_start(File::open(&path)?));
        assert!(matches!(
            futures_util::poll!(&mut next),
            std::task::Poll::Ready(Ok(_))
        ));
        Ok(())
    }

    #[test]
    fn a_cold_start_leaves_the_settings_store_private() -> anyhow::Result<()> {
        let root = tempfile::tempdir()?;
        let config = root.path().join("providers/simple");
        let paths = Paths::prepare(config.clone(), root.path().to_owned(), Profile::Simple)?;
        assert!(private_file::check_existing(&config.join("settings.lock"))?);
        assert!(!private_file::check_existing(
            &config.join("settings.json")
        )?);
        assert!(paths.socket().as_os_str().len() < 104);
        Ok(())
    }
}
