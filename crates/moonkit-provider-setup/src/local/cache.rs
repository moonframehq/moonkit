//! Streaming model downloads. Work below the host-authorized directory
//! capability. Never publish a partial GGUF or a subset of an MLX repository.

use std::{
    collections::HashMap,
    io::{self, Read},
    path::{Component, Path, PathBuf},
    sync::{Arc, Weak},
    time::Duration,
};

use {
    base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD},
    cap_fs_ext::{DirExt, FollowSymlinks, OpenOptionsFollowExt},
    cap_std::fs::{Dir, OpenOptions},
    futures_util::TryStreamExt,
    serde::Deserialize,
    tokio::{
        io::AsyncWriteExt,
        sync::{Mutex, Semaphore},
        task::spawn_blocking,
        time::Instant,
    },
};

use crate::{
    CancellationToken, Error, Result,
    local::{
        Backend, LocalModelEntry, Source,
        hub::{HubTransport, RemoteFile, cancellable, file_url, mlx_files},
        valid_component,
    },
};

/// Cumulative bytes across all shards, including the current file.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Deserialize, serde::Serialize)]
pub enum DownloadProgress {
    Starting,
    Transferring { downloaded: u64, total: Option<u64> },
    Cached,
    Complete { downloaded: u64 },
}

/// A validated cache path. The host must keep the cache private and use
/// only data-only loaders, without remote code or executable templates.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CachedModel {
    pub path: PathBuf,
    pub downloaded_bytes: u64,
}

pub struct ModelCache {
    root: Arc<Dir>,
    path: PathBuf,
    writers: Mutex<HashMap<PathBuf, Weak<Semaphore>>>,
}

/// Blocking filesystem work stays off the async executor.
async fn disk<T: Send + 'static>(job: impl FnOnce() -> Result<T> + Send + 'static) -> Result<T> {
    spawn_blocking(job)
        .await
        .map_err(|e| Error::Cache(io::Error::other(e)))?
}

struct Target {
    relative: PathBuf,
    source: Source,
    backend: Backend,
}

impl Target {
    fn resolve(entry: &LocalModelEntry, root: &Path) -> Result<Self> {
        let source = match &entry.source {
            Source::Registry(_) => entry.registry_source()?.0,
            Source::Path(..) | Source::Gguf { .. } | Source::Mlx { .. } => entry.source.clone(),
        };
        let relative = match &source {
            Source::Path(_, path) => path
                .strip_prefix(root)
                .map_err(|_| Error::InvalidLocalModel)?
                .to_owned(),
            Source::Registry(_) => return Err(Error::UnknownLocalModel),
            Source::Gguf { repo, filename } if matches!(entry.source, Source::Gguf { .. }) => {
                PathBuf::from("custom").join(repo).join(filename)
            },
            Source::Gguf { filename, .. } => PathBuf::from(filename),
            Source::Mlx { repo } => {
                // Keep Moltis's cache name where owner__repo is unambiguous.
                let name = repo.replace('/', "__");
                if repo.contains("__") || name.contains("___") {
                    PathBuf::from("mlx").join(format!("~{}", URL_SAFE_NO_PAD.encode(repo)))
                } else {
                    PathBuf::from("mlx").join(name)
                }
            },
        };
        if relative.file_name().is_none()
            || !relative
                .components()
                .all(|c| matches!(c, Component::Normal(_)))
        {
            return Err(Error::InvalidLocalModel);
        }
        Ok(Self {
            source,
            relative,
            backend: entry.backend(),
        })
    }
}

impl ModelCache {
    /// Open an existing private directory chosen by the execution host.
    pub async fn open(path: impl AsRef<Path>) -> Result<Self> {
        let path = path.as_ref().to_owned();
        disk(move || {
            if !path.is_absolute() || !path.symlink_metadata().map_err(Error::Cache)?.is_dir() {
                return Err(Error::InvalidLocalModel);
            }
            let root =
                Dir::open_ambient_dir(&path, cap_std::ambient_authority()).map_err(Error::Cache)?;
            Ok(Self {
                root: Arc::new(root),
                path,
                writers: Mutex::default(),
            })
        })
        .await
    }

    /// Verify cache completeness without issuing any HTTP requests.
    pub async fn cached_path(&self, entry: &LocalModelEntry) -> Result<Option<PathBuf>> {
        let target = Target::resolve(entry, &self.path)?;
        let root = self.root.clone();
        let path = self.path.join(&target.relative);
        disk(move || {
            let parent = match open_parent(&root, &target.relative, Mode::Existing) {
                Err(Error::Cache(e)) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
                result => result?,
            };
            let name = target
                .relative
                .file_name()
                .ok_or(Error::InvalidLocalModel)?;
            match parent.symlink_metadata(name) {
                Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
                Err(e) => return Err(Error::Cache(e)),
                Ok(metadata) if metadata.is_symlink() => return Err(Error::InvalidWeights),
                Ok(_) => {},
            }
            validate(&parent, Path::new(name), target.backend)?;
            Ok(Some(path))
        })
        .await
    }

    /// Serialize writers of the same artifact. Dropping the future or
    /// cancelling before publication discards the staged files.
    pub async fn ensure_cached(
        &self,
        entry: &LocalModelEntry,
        hub: &impl HubTransport,
        cancel: &CancellationToken,
        mut progress: impl FnMut(DownloadProgress),
    ) -> Result<CachedModel> {
        let target = Target::resolve(entry, &self.path)?;
        let writer = {
            let mut writers = self.writers.lock().await;
            writers.retain(|_, gate| gate.strong_count() > 0);
            let weak = writers.entry(target.relative.clone()).or_default();
            weak.upgrade().unwrap_or_else(|| {
                let gate = Arc::new(Semaphore::new(1));
                *weak = Arc::downgrade(&gate);
                gate
            })
        };
        let _permit = cancellable(cancel, async {
            writer.acquire().await.map_err(|_| Error::Cancelled)
        })
        .await?;
        if let Some(path) = cancellable(cancel, self.cached_path(entry)).await? {
            progress(DownloadProgress::Cached);
            return Ok(CachedModel {
                path,
                downloaded_bytes: 0,
            });
        }
        progress(DownloadProgress::Starting);
        let (repo, files) = match &target.source {
            Source::Mlx { repo } => (repo, cancellable(cancel, mlx_files(hub, repo)).await?),
            Source::Gguf { repo, filename } => (repo, vec![RemoteFile {
                path: filename.clone(),
                size: None,
            }]),
            Source::Path(..) | Source::Registry(_) => return Err(Error::InvalidWeights),
        };
        let relative = target.relative;
        let path = self.path.join(&relative);
        let root = self.root.clone();
        let (mut stage, directory) =
            disk(move || Stage::create(&root, &relative, target.backend)).await?;
        let result = stage
            .transfer(directory, hub, repo, files, &mut progress, cancel)
            .await;
        // A blocking task performs the final check and atomic rename. Error
        // and cancellation paths wait for staging cleanup before returning.
        let cancel = cancel.clone();
        let downloaded_bytes = disk(move || {
            let result = result
                .and_then(|(directory, bytes)| stage.publish(directory, &cancel).map(|()| bytes));
            if let Some(path) = stage.temporary.take()
                && let Err(e) = stage.parent.remove_dir_all(path)
                && e.kind() != io::ErrorKind::NotFound
            {
                return Err(Error::Cache(e));
            }
            result
        })
        .await?;
        progress(DownloadProgress::Complete {
            downloaded: downloaded_bytes,
        });
        Ok(CachedModel {
            path,
            downloaded_bytes,
        })
    }
}

enum Mode {
    Existing,
    Create,
}

fn open_parent(root: &Dir, relative: &Path, mode: Mode) -> Result<Dir> {
    let mut parent = root.try_clone().map_err(Error::Cache)?;
    for component in relative
        .parent()
        .ok_or(Error::InvalidLocalModel)?
        .components()
    {
        let Component::Normal(name) = component else {
            return Err(Error::InvalidLocalModel);
        };
        if matches!(mode, Mode::Create)
            && let Err(e) = parent.create_dir(name)
            && e.kind() != io::ErrorKind::AlreadyExists
        {
            return Err(Error::Cache(e));
        }
        parent = parent.open_dir_nofollow(name).map_err(Error::Cache)?;
    }
    Ok(parent)
}

fn read_regular(dir: &Dir, name: &Path) -> Result<cap_std::fs::File> {
    let meta = dir.symlink_metadata(name).map_err(Error::Cache)?;
    if !meta.is_file() || meta.len() == 0 {
        return Err(Error::InvalidWeights);
    }
    dir.open_with(
        name,
        OpenOptions::new().read(true).follow(FollowSymlinks::No),
    )
    .map_err(Error::Cache)
}

fn validate(parent: &Dir, name: &Path, backend: Backend) -> Result<()> {
    if backend == Backend::Gguf {
        let mut magic = [0; 4];
        read_regular(parent, name)?
            .read_exact(&mut magic)
            .map_err(Error::Cache)?;
        if &magic != b"GGUF" {
            return Err(Error::InvalidWeights);
        }
        return Ok(());
    }
    let dir = parent.open_dir_nofollow(name).map_err(Error::Cache)?;
    for file in dir.entries().map_err(Error::Cache)? {
        let file = file.map_err(Error::Cache)?;
        if !file.file_type().map_err(Error::Cache)?.is_file() {
            return Err(Error::InvalidWeights);
        }
    }
    read_regular(&dir, Path::new("config.json"))?;
    let index = Path::new("model.safetensors.index.json");
    match dir.symlink_metadata(index) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => {
            read_regular(&dir, Path::new("model.safetensors"))?;
            return Ok(());
        },
        Err(e) => return Err(Error::Cache(e)),
        Ok(_) => {},
    }
    #[derive(Deserialize)]
    struct Index {
        weight_map: HashMap<String, String>,
    }
    let file = read_regular(&dir, index)?;
    let index: Index =
        serde_json::from_reader(file.take(16 * 1024 * 1024)).map_err(|_| Error::InvalidWeights)?;
    if index.weight_map.is_empty() {
        return Err(Error::InvalidWeights);
    }
    let mut shards = index.weight_map.into_values().collect::<Vec<_>>();
    shards.sort_unstable();
    shards.dedup();
    for name in shards {
        if !valid_component(&name) || name.contains('/') || !name.ends_with(".safetensors") {
            return Err(Error::InvalidWeights);
        }
        read_regular(&dir, Path::new(&name))?;
    }
    Ok(())
}

struct Stage {
    parent: Arc<Dir>,
    temporary: Option<PathBuf>,
    destination: PathBuf,
    backend: Backend,
    runtime: tokio::runtime::Handle,
}

impl Stage {
    fn create(root: &Dir, relative: &Path, backend: Backend) -> Result<(Self, Dir)> {
        let parent = open_parent(root, relative, Mode::Create)?;
        let destination = PathBuf::from(relative.file_name().ok_or(Error::InvalidLocalModel)?);
        let temporary = PathBuf::from(format!(".download-{:032x}", rand::random::<u128>()));
        parent.create_dir(&temporary).map_err(Error::Cache)?;
        let directory = parent.open_dir_nofollow(&temporary).map_err(|error| {
            let _ = parent.remove_dir(&temporary);
            Error::Cache(error)
        })?;
        Ok((
            Self {
                parent: Arc::new(parent),
                destination,
                temporary: Some(temporary),
                backend,
                runtime: tokio::runtime::Handle::current(),
            },
            directory,
        ))
    }

    async fn transfer(
        &self,
        mut directory: Dir,
        hub: &impl HubTransport,
        repo: &str,
        files: Vec<RemoteFile>,
        progress: &mut impl FnMut(DownloadProgress),
        cancel: &CancellationToken,
    ) -> Result<(Dir, u64)> {
        let mut total = files
            .iter()
            .try_fold(0u64, |sum, f| sum.checked_add(f.size?));
        let mut downloaded = 0u64;
        let mut last = Instant::now();
        for remote in files {
            let mut reply = cancellable(cancel, hub.get(file_url(repo, &remote.path)?)).await?;
            if let (Some(listed), Some(length)) = (remote.size, reply.content_length)
                && listed != length
            {
                return Err(Error::InvalidWeights);
            }
            if self.backend == Backend::Gguf {
                total = reply.content_length;
            }
            let name = match self.backend {
                Backend::Gguf => "model.gguf".to_owned(),
                Backend::Mlx => remote.path,
            };
            let (dir, file) = disk(move || {
                let file = directory
                    .open_with(
                        &name,
                        OpenOptions::new()
                            .write(true)
                            .create_new(true)
                            .follow(FollowSymlinks::No),
                    )
                    .map_err(Error::Cache)?;
                Ok((directory, file.into_std()))
            })
            .await?;
            directory = dir;
            let mut file = tokio::fs::File::from_std(file);
            let start = downloaded;
            progress(DownloadProgress::Transferring { downloaded, total });
            let expected = remote.size.or(reply.content_length);
            while let Some(chunk) = cancellable(cancel, reply.chunks.try_next()).await? {
                downloaded = downloaded
                    .checked_add(chunk.len() as u64)
                    .ok_or(Error::InvalidWeights)?;
                if expected.is_some_and(|size| downloaded - start > size) {
                    return Err(Error::InvalidWeights);
                }
                file.write_all(&chunk).await.map_err(Error::Cache)?;
                if last.elapsed() >= Duration::from_millis(100) {
                    progress(DownloadProgress::Transferring { downloaded, total });
                    last = Instant::now();
                }
            }
            if downloaded == start || expected.is_some_and(|size| downloaded - start != size) {
                return Err(Error::InvalidWeights);
            }
            file.flush().await.map_err(Error::Cache)?;
            progress(DownloadProgress::Transferring { downloaded, total });
        }
        Ok((directory, downloaded))
    }

    fn publish(&mut self, directory: Dir, cancel: &CancellationToken) -> Result<()> {
        let temporary = self.temporary.as_ref().ok_or(Error::InvalidWeights)?;
        // cap-std denies delete sharing on Windows. Close the MLX directory
        // before renaming it. GGUF needs the handle only until its file moves.
        let (dir, name) = match self.backend {
            Backend::Mlx => {
                drop(directory);
                (self.parent.as_ref(), temporary.as_path())
            },
            Backend::Gguf => (&directory, Path::new("model.gguf")),
        };
        validate(dir, name, self.backend)?;
        if cancel.is_cancelled() {
            return Err(Error::Cancelled);
        }
        dir.rename(name, &self.parent, &self.destination)
            .map_err(Error::Cache)?;
        if self.backend == Backend::Mlx {
            self.temporary = None;
        }
        Ok(())
    }
}

impl Drop for Stage {
    fn drop(&mut self) {
        let Some(path) = self.temporary.take() else {
            return;
        };
        let parent = self.parent.clone();
        self.runtime.spawn_blocking(move || {
            let _ = parent.remove_dir_all(path);
        });
    }
}
