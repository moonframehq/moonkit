//! Only explicitly consented search and download operations have network
//! effects. The host service handles native weights, leases and cache I/O.
use {
    crate::protocol::ModelStatus,
    std::time::{Duration, Instant},
};

use {
    crate::protocol::{
        LocalModel, LocalSearchResult, LocalState, LocalSuggestion, Model, Provider,
    },
    moonkit_provider_setup::local::{
        DownloadProgress, Hardware, HubTransport, HuggingFace, ModelState,
        download_progress_percent, search_hf,
    },
    uuid::Uuid,
};

use {
    super::*,
    crate::local_models::{self, Operation, Status},
};

fn backend(name: &str) -> Result<Backend> {
    match name {
        "GGUF" => Ok(Backend::Gguf),
        "MLX" => Ok(Backend::Mlx),
        _ => Err(Error::Invalid),
    }
}

fn label(backend: Backend) -> &'static str {
    match backend {
        Backend::Gguf => "GGUF",
        Backend::Mlx => "MLX",
    }
}

fn source(kind: Backend, id: &str, filename: Option<&str>) -> Result<LocalModelEntry> {
    if id.len() > 256 || id.trim() != id || id.chars().any(char::is_control) {
        return Err(Error::Invalid);
    }
    match (kind, filename) {
        (Backend::Gguf, Some(filename)) => LocalModelEntry::custom_gguf(id, filename),
        (Backend::Mlx, None) if id.contains('/') => LocalModelEntry::custom_mlx(id),
        (_, None) => LocalModelEntry::registered(id, kind),
        _ => return Err(Error::Invalid),
    }
    .map_err(|_| Error::Invalid)
}

fn hardware(info: Hardware) -> Result<LocalState> {
    let mut output = LocalState {
        total_ram_gb: info.total_ram_gb,
        ..LocalState::default()
    };
    for (backend, available) in [
        (Backend::Gguf, info.gguf_available),
        (Backend::Mlx, info.mlx_available),
    ] {
        if !available {
            continue;
        }
        output.backends.push(label(backend).into());
        if let Some(id) = info.suggested(backend) {
            let entry = LocalModelEntry::registered(id, backend)?;
            output.suggestions.push(LocalSuggestion {
                id: id.into(),
                backend: label(backend).into(),
                name: entry.display_name().into(),
            });
        }
    }
    Ok(output)
}

fn model(entry: &LocalModelEntry, status: Status) -> LocalModel {
    let (state, bytes) = match status.state {
        ModelState::Active { memory_bytes } => ("active", memory_bytes),
        ModelState::Idle { memory_bytes, .. } => ("idle", memory_bytes),
        ModelState::Unloaded if status.cached => ("unloaded", 0),
        ModelState::Unloaded => ("missing", 0),
    };
    LocalModel {
        id: entry.id().into(),
        backend: label(entry.backend()).into(),
        name: entry.display_name().into(),
        state: state.into(),
        bytes,
        gpu_layers: entry.gpu_layers,
        idle_timeout_secs: entry.idle_timeout_secs,
    }
}

fn registration(entry: LocalModelEntry) -> Account {
    let model = Model {
        id: entry.id().into(),
        choice: Uuid::new_v4().to_string(),
        enabled: true,
        status: ModelStatus::Untested,
        ..Model::default()
    };
    let provider = Provider {
        id: Uuid::new_v4().to_string(),
        kind: KIND.into(),
        alias: format!("On device · {}", entry.display_name()),
        endpoint: endpoint(entry.backend()).into(),
        ready: true,
        enabled: true,
        models: vec![model],
        ..Provider::default()
    };
    Account {
        provider,
        local: Some(entry),
        slot: None,
        oauth: false,
    }
}

fn progress(item: DownloadProgress) -> String {
    match item {
        DownloadProgress::Starting => "Starting model download…".into(),
        DownloadProgress::Cached => "Model is already cached.".into(),
        DownloadProgress::Complete { downloaded } => format!("Downloaded {downloaded} bytes."),
        DownloadProgress::Transferring { downloaded, total } => {
            match download_progress_percent(downloaded, total) {
                Some(percent) => format!("Downloading model… {percent:.1}% ({downloaded} bytes)"),
                None => format!("Downloading model… {downloaded} bytes"),
            }
        },
    }
}

async fn request(
    host: &Host,
    operation: Operation,
    cancel: &CancellationToken,
    emit: &impl Fn(Event) -> Result<()>,
) -> Result<Status> {
    let mut last = None::<Instant>;
    let result = local_models::manage(&host.profile, operation, cancel, |item| {
        if matches!(item, DownloadProgress::Transferring { .. }) {
            if last.is_some_and(|time| time.elapsed() < Duration::from_millis(100)) {
                return;
            }
            last = Some(Instant::now());
        }
        if emit(Event::Progress {
            message: progress(item),
        })
        .is_err()
        {
            cancel.cancel();
        }
    })
    .await;
    if cancel.is_cancelled() {
        return Err(Error::Cancelled);
    }
    Ok(result?)
}

fn index(state: &Settings, id: &str) -> Result<usize> {
    state
        .accounts
        .iter()
        .position(|a| a.local.as_ref().is_some_and(|entry| entry.id() == id))
        .ok_or(Error::Missing)
}

async fn search(
    hub: &impl HubTransport,
    kind: Backend,
    query: &str,
    cancel: &CancellationToken,
) -> Result<Vec<LocalSearchResult>> {
    Ok(search_hf(hub, kind, query.trim(), 20, cancel)
        .await?
        .into_iter()
        .filter(|item| item.id.len() <= 256)
        .map(|item| LocalSearchResult {
            id: item.id,
            downloads: item.downloads,
            likes: item.likes,
        })
        .collect())
}

pub(super) async fn run(
    host: &Host,
    state: Settings,
    action: LocalAction,
    cancel: &CancellationToken,
    emit: &impl Fn(Event) -> Result<()>,
) -> Result<Snapshot> {
    apply(host, state, action, cancel, emit, async |operation| {
        request(host, operation, cancel, emit).await
    })
    .await
}

async fn apply(
    host: &Host,
    mut state: Settings,
    action: LocalAction,
    cancel: &CancellationToken,
    emit: &impl Fn(Event) -> Result<()>,
    manage: impl AsyncFn(Operation) -> Result<Status>,
) -> Result<Snapshot> {
    if cancel.is_cancelled() {
        return Err(Error::Cancelled);
    }
    let mut results = Vec::new();
    let mut changed = false;
    let status = match action {
        LocalAction::Status => manage(Operation::Hardware).await?,
        LocalAction::Search {
            backend: kind,
            query,
            ..
        } => {
            let kind = backend(&kind)?;
            if query.len() > 256 || query.chars().any(char::is_control) {
                return Err(Error::Invalid);
            }
            let status = manage(Operation::Hardware).await?;
            if !hardware(status.hardware)?
                .backends
                .iter()
                .any(|n| n == label(kind))
            {
                return Err(Error::Unavailable);
            }
            emit(Event::Progress {
                message: "Searching Hugging Face…".into(),
            })?;
            let hub = HuggingFace::public()?;
            results = search(&hub, kind, &query, cancel).await?;
            status
        },
        LocalAction::Download {
            backend: kind,
            id,
            filename,
            ..
        } => {
            let mut entry = source(backend(&kind)?, &id, filename.as_deref())?;
            if let Ok(i) = index(&state, entry.id()) {
                let old = state.accounts[i].local.as_ref().ok_or(Error::Missing)?;
                if old.backend() != entry.backend() {
                    return Err(Error::Invalid);
                }
                entry = old.clone();
            } else {
                changed = true;
            }
            let info = manage(Operation::Hardware).await?;
            info.hardware.validate(&entry)?;
            host.load()?.check(state.revision)?;
            let status = manage(Operation::Download(entry.clone())).await?;
            if !status.cached {
                return Err(Error::Missing);
            }
            if changed {
                state.accounts.push(registration(entry));
            }
            status
        },
        LocalAction::Load { ref id }
        | LocalAction::Unload { ref id }
        | LocalAction::Remove { ref id, .. }
        | LocalAction::Settings { ref id, .. } => {
            let i = index(&state, id)?;
            let entry = state.accounts[i].local.as_mut().ok_or(Error::Missing)?;
            let (operation, message) = match action {
                LocalAction::Load { .. } => (Operation::Load(entry.clone()), "Loading model…"),
                LocalAction::Unload { .. } => {
                    (Operation::Unload(entry.clone()), "Unloading model…")
                },
                LocalAction::Remove { .. } => (
                    Operation::Remove(entry.clone()),
                    "Removing model registration…",
                ),
                LocalAction::Settings { gpu_layers, .. } if gpu_layers <= 1024 => (
                    Operation::Remove(entry.clone()),
                    "Applying local model settings…",
                ),
                LocalAction::Status
                | LocalAction::Search { .. }
                | LocalAction::Download { .. }
                | LocalAction::Settings { .. } => return Err(Error::Invalid),
            };
            emit(Event::Progress {
                message: message.into(),
            })?;
            let status = manage(operation).await?;
            match action {
                LocalAction::Remove { .. } => {
                    let removed = state.accounts.remove(i);
                    if removed
                        .provider
                        .models
                        .iter()
                        .any(|m| state.default_choice.as_ref() == Some(&m.choice))
                    {
                        state.default_choice = None;
                        state.selection_required = true;
                    }
                    changed = true;
                },
                LocalAction::Settings {
                    gpu_layers,
                    idle_timeout_secs,
                    ..
                } => {
                    entry.gpu_layers = gpu_layers;
                    entry.idle_timeout_secs = idle_timeout_secs;
                    changed = true;
                },
                LocalAction::Status
                | LocalAction::Search { .. }
                | LocalAction::Download { .. }
                | LocalAction::Load { .. }
                | LocalAction::Unload { .. } => {},
            }
            status
        },
    };
    if cancel.is_cancelled() {
        return Err(Error::Cancelled);
    }
    let mut local = hardware(status.hardware)?;
    local.results = results;
    for entry in state.accounts.iter().filter_map(|a| a.local.as_ref()) {
        // A broken cache must not hide other models or prevent cleanup.
        let inspected = match manage(Operation::Inspect(entry.clone())).await {
            Err(Error::Local(local_models::Error::Rejected(local_models::Failure::Cache))) => {
                Status {
                    hardware: status.hardware,
                    cached: false,
                    state: ModelState::Unloaded,
                }
            },
            result => result?,
        };
        local.models.push(model(entry, inspected));
    }
    if changed {
        state.validate_local()?;
        state.ensure_default();
        state = host.commit(state, None, cancel).await?;
    } else {
        host.load()?.check(state.revision)?;
    }
    let mut snapshot = state.snapshot(&host.profile);
    snapshot.local = Some(local);
    Ok(snapshot)
}

#[cfg(test)]
mod tests;
