//! Host-only provider management. Only this process and the built-in
//! worker resolve credentials. Neither returns them to the chat client.

// keep-sorted start
mod auth;
mod auxiliary;
mod availability;
mod credentials;
mod error;
mod imports;
mod limits;
mod local;
mod remote;
mod routing;
mod service;
mod settings;
mod store;
mod tuning;
mod worker;
// keep-sorted end

#[cfg(test)]
mod tests;

use std::{
    io::{self, BufRead, IsTerminal, Read, Write},
    process::ExitCode,
    sync::Arc,
    time::Duration,
};

use {
    crate::protocol::{
        Control, EVENT_LIMIT, Event, Operation, REQUEST_LIMIT, Request, Response, Snapshot, VERSION,
    },
    moonkit_llm::LlmProvider,
    moonkit_provider_setup::CancellationToken,
    zeroize::Zeroizing,
};

pub(crate) use worker::with_session;
use {
    error::{Error, Result},
    store::Host,
};

pub(crate) struct Resolved {
    pub provider: Arc<dyn LlmProvider>,
    pub choice: String,
    pub model: String,
    pub reasoning: Option<moonkit_llm::ReasoningEffort>,
}

/// No keyring or network access. In this revision, each model's fallbacks
/// are an ordered, validated list of exact choices in the same profile.
/// Only use the primary's direct list, after confirming the destinations.
/// Recheck the revision after resolving and before dispatch.
pub(crate) fn snapshot(profile: &str) -> Result<Snapshot> {
    let host = Host::new(profile)?;
    let state = host.current()?;
    worker::invalidate(&host, state.revision);
    Ok(state.worker_snapshot(profile))
}

/// Keep all checks on the same private file and profile as resolution.
/// Safe from a blocking thread with no worker task-local state.
pub(crate) fn revision(profile: &str) -> Result<u64> {
    Ok(Host::new(profile)?.current()?.revision)
}

/// Resolve the exact saved choice on each turn. Never reinterpret an
/// unknown or removed choice as permission to use a different endpoint.
pub(crate) async fn resolve(profile: &str, choice: Option<&str>) -> Result<Resolved> {
    // Host construction reads environment only. Offload the actual file I/O.
    resolve_on(Host::new(profile)?, choice).await
}

async fn resolve_on(host: Host, choice: Option<&str>) -> Result<Resolved> {
    let reader = host.clone();
    let state = tokio::task::spawn_blocking(move || reader.current()).await??;
    let (account, model) = state.resolve(choice)?;
    let provider: Arc<dyn LlmProvider> = if account.local.is_some() {
        local::resolve(&host, account).await?
    } else {
        let access = host
            .endpoint(account, state.revision, &CancellationToken::new())
            .await?;
        Arc::new(tuning::provider(
            &access.endpoint,
            &account.provider.kind,
            model,
        )?)
    };
    let revision = state.revision;
    tokio::task::spawn_blocking(move || host.current()?.check(revision)).await??;
    Ok(Resolved {
        provider,
        choice: model.choice.clone(),
        model: model.id.clone(),
        reasoning: model.reasoning,
    })
}

/// Serve one private provider management request on stdio.
pub async fn run() -> ExitCode {
    if io::stdin().is_terminal() || io::stdout().is_terminal() {
        return ExitCode::FAILURE;
    }
    let terminal = match serve().await {
        Ok(snapshot) => Event::Result { snapshot },
        Err(error) => error.event(),
    };
    if write_event(terminal).is_ok() {
        ExitCode::SUCCESS
    } else {
        ExitCode::FAILURE
    }
}

fn write_event(event: Event) -> Result<()> {
    let mut line = Zeroizing::new(serde_json::to_vec(&Response {
        version: VERSION,
        event,
    })?);
    line.push(b'\n');
    if line.len() > EVENT_LIMIT {
        return Err(Error::TooLarge);
    }
    let mut out = io::stdout().lock();
    out.write_all(&line)?;
    out.flush()?;
    Ok(())
}

fn read_input<T: serde::de::DeserializeOwned>(input: impl BufRead) -> Result<T> {
    let mut line = Zeroizing::new(Vec::new());
    input
        .take((REQUEST_LIMIT + 1) as u64)
        .read_until(b'\n', &mut line)?;
    if line.len() > REQUEST_LIMIT {
        return Err(Error::TooLarge);
    }
    if !line.ends_with(b"\n") {
        return Err(Error::Protocol);
    }
    serde_json::from_slice(&line).map_err(|_| Error::Protocol)
}

fn read_request(input: impl BufRead) -> Result<Request> {
    let request: Request = read_input(input)?;
    if request.version != VERSION {
        return Err(Error::Protocol);
    }
    Ok(request)
}

type Callback = tokio::sync::oneshot::Receiver<Result<secrecy::SecretString>>;

fn read_callback(mut input: impl BufRead) -> Result<secrecy::SecretString> {
    if input.fill_buf()?.is_empty() {
        return Err(Error::Cancelled);
    }
    match read_input(input)? {
        Control::Callback { input } => Ok(input.into()),
        Control::Cancel => Err(Error::Cancelled),
    }
}

async fn serve() -> Result<Snapshot> {
    let session = remote::Session::start(io::stdout().lock())?;
    let request = read_request(io::stdin().lock())?;
    session.authorize(&request)?;
    let mut snapshot = process(request).await?;
    // Only interactive local management needs to enumerate source options.
    if session.imports_allowed {
        snapshot.imports = imports::options();
    }
    Ok(snapshot)
}

async fn process(request: Request) -> Result<Snapshot> {
    let host = Host::new(&request.profile)?;
    if matches!(request.op, Operation::Snapshot) {
        return Ok(host.load()?.snapshot(&host.profile));
    }
    let cancel = CancellationToken::new();
    let disconnected = cancel.clone();
    let manual = matches!(request.op, Operation::OauthManual { .. });
    let (tx, rx) = tokio::sync::oneshot::channel();
    // Only manual login accepts a second line. EOF and any further input
    // still revoke the operation, including during token exchange.
    std::thread::Builder::new()
        .name("provider-control".into())
        .spawn(move || {
            let mut stdin = io::stdin().lock();
            if manual {
                let callback = read_callback(&mut stdin);
                let failed = callback.is_err();
                if tx.send(callback).is_err() || failed {
                    return;
                }
            }
            let _ = stdin.read(&mut [0u8; 1]);
            disconnected.cancel();
        })?;
    let timeout = request.op.helper_timeout();
    timed(
        timeout,
        &cancel,
        host.execute(request.op, &cancel, &write_event, manual.then_some(rx)),
    )
    .await
}

async fn timed<T>(
    timeout: Duration,
    cancel: &CancellationToken,
    work: impl Future<Output = Result<T>>,
) -> Result<T> {
    tokio::select! {
        biased;
        () = cancel.cancelled() => Err(Error::Cancelled),
        () = tokio::time::sleep(timeout) => {
            cancel.cancel();
            Err(Error::Timeout)
        },
        result = work => result,
    }
}
