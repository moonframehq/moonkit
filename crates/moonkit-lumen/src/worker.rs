//! Private stdio ACP server. Exactly one session per worker. The parent
//! remains responsible for chat history, permission UI and process lifetime.

// keep-sorted start
mod children;
mod continuity;
mod effects;
mod host;
mod jobs;
mod journal;
mod mcp;
mod output;
mod routing;
mod session;
mod tools;
// keep-sorted end

use std::{
    io::{BufRead, BufReader, Read},
    time::Duration,
};

use {acp::v1 as wire, moonkit_llm::ReasoningEffort, serde_json::Value, tokio::sync::mpsc};

use crate::{
    harness::{out, steer},
    providers,
    rpc::{self, Inbound},
};

pub use session::inventory;
use {
    host::Host,
    output::Outbox,
    session::{OpenMode, Session},
};

type Response = Result<Value, wire::Error>;
const MAX_INPUT: u64 = 32 * 1024 * 1024;

/// Pending ACP output. Shut down the runtime before calling [Shutdown::finish]
/// so cancelled background tasks cannot hold the queue open.
#[must_use = "Drain the writer after shutting down the runtime"]
pub struct Shutdown {
    outcome: crate::Result<()>,
    writer: std::thread::JoinHandle<std::io::Result<()>>,
}

impl Shutdown {
    /// Wait for queued messages to reach the client and return the session result.
    pub fn finish(self) -> crate::Result<()> {
        self.writer.join().map_err(|_| crate::Error::AgentEnded)??;
        self.outcome
    }
}

/// Serve one ACP session over this helper process's stdio.
pub async fn run() -> crate::Result<Shutdown> {
    let (send, receive) = mpsc::channel(8);
    std::thread::Builder::new()
        .name("lumen-requests".into())
        .spawn(move || {
            let mut reader = BufReader::new(std::io::stdin());
            let mut line = Vec::new();
            loop {
                line.clear();
                match reader
                    .by_ref()
                    .take(MAX_INPUT + 1)
                    .read_until(b'\n', &mut line)
                {
                    Ok(n) if n > 0 && n as u64 <= MAX_INPUT => {},
                    _ => break,
                }
                if let Some(request) = rpc::classify(&line)
                    && send.blocking_send(request).is_err()
                {
                    break;
                }
            }
        })?;
    let (output, writer) = Outbox::spawn(std::io::stdout())?;
    let result = {
        // A broken output pipe also ends a provider stuck waiting for input.
        tokio::select! {
            biased;
            ()=output.disconnected()=>Err(crate::Error::AgentEnded),
            result=providers::with_session(serve(receive,output.clone()))=>result,
        }
    };
    Ok(Shutdown {
        outcome: result,
        writer,
    })
}

async fn serve(mut input: mpsc::Receiver<Inbound>, output: Outbox) -> crate::Result<()> {
    let mut initialized = false;
    let mut active: Option<Session> = None;
    // glibc walks every arena on trim. Reuse the freed pages during a
    // burst, then return them once after the worker goes quiet.
    let mut trim_pending = false;
    loop {
        let message = tokio::select! {
            biased;
            incoming = input.recv() => incoming,
            () = tokio::time::sleep(Duration::from_millis(100)), if trim_pending => {
                trim_pending = false;
                if let Some(app)=crate::platform::get(){app.release_memory();}
                continue;
            }
        };
        let Some(message) = message else {
            break;
        };
        if let Inbound::Notification { method, params } = &message
            && method == crate::project::STOP_METHOD
            && let Some(jobs) = active.as_ref().and_then(|s| s.jobs.as_ref())
            && let Some(card) = params["callId"].as_str()
        {
            jobs.stop(card).await;
            continue;
        }
        let Inbound::Request { id, method, params } = message else {
            continue;
        };
        let result = match method.as_str() {
            "initialize" if !initialized => {
                initialized = true;
                out::initialized()
            },
            "session/new" | "session/load" if initialized && active.is_none() => {
                let mode = match method.as_str() {
                    "session/load" => OpenMode::Resume,
                    _ => OpenMode::New,
                };
                Session::open(params, mode, &output)
                    .await
                    .map(|(session, result)| {
                        active = Some(session);
                        result
                    })
            },
            "session/prompt" | "session/set_config_option" | "session/set_model" => {
                let Some(session) = active.as_mut().filter(|s| params["sessionId"] == s.id) else {
                    output.respond(&id, Err(wire::Error::invalid_params()))?;
                    continue;
                };
                if method == "session/prompt" {
                    prompt(session, params, &mut input, &output).await
                } else {
                    session.choose(params, method == "session/set_model").await
                }
            },
            _ => Err(wire::Error::method_not_found()),
        };
        let loaded = method == "session/load" && result.is_ok();
        let sent = output.respond(&id, result);
        // For a plain follow-up the new file has already been synced and
        // atomically renamed. Overlap the directory flush with ACP output
        // and the parent's receipt. Never process another request on failure.
        if let Some(session) = active.as_mut()
            && std::mem::take(&mut session.sync_after_reply)
        {
            journal::sync_parent(&session.path)?;
        }
        sent?;
        if active
            .as_ref()
            .is_some_and(|s| s.effects.durability.failed())
        {
            return Err(crate::Error::AgentEnded);
        }
        if cfg!(all(target_os = "linux", target_env = "gnu")) && method == "session/prompt" {
            trim_pending = true;
        }
        // Wake and handoff can discard replay updates until the load
        // response. Send current warnings and title after that boundary.
        if loaded && let Some(session) = &active {
            let host = Host::new(&session.id, &session.state.cwd, &output);
            if let Some(warning) = session.effects.warning() {
                host.warning(warning);
            }
            if let Some(title) = &session.state.title {
                host.title(title.clone());
            }
        }
    }
    Ok(())
}

async fn prompt(
    session: &mut Session,
    params: Value,
    input: &mut mpsc::Receiver<Inbound>,
    output: &Outbox,
) -> Response {
    let request: wire::PromptRequest =
        serde_json::from_value(params).map_err(|_| wire::Error::invalid_params())?;
    let message = session::message(request.prompt)?;
    let id = session.id.clone();
    let cwd = session.state.cwd.clone();
    let mut host = Host::new(&id, &cwd, output);
    host.jobs = session.jobs.clone();
    host.effects = Some(session.effects.clone());
    host.resumed = session.resumed;
    let result = drive(session, message, &host, input, output).await;
    let saved = host.continuation.recover(session);
    // A chosen Stop is final. A lost parent or broken pipe leaves the
    // display-only suffix for the next helper.
    if result
        .as_ref()
        .is_ok_and(|r| r["stopReason"] == "cancelled")
        && host.journal.discard(&session.path).is_err()
    {
        host.warning("Could not clear the interrupted reply from private storage.");
    }
    if let Some(warning) = session.effects.warning() {
        host.warning(warning);
    } else if saved {
        host.notice(continuity::INTERRUPTED);
    }
    host.finish(session);
    result.map_err(|error| host.interrupted(error, saved))
}

async fn drive(
    session: &mut Session,
    message: moonkit_llm::ChatMessage,
    host: &Host<'_>,
    input: &mut mpsc::Receiver<Inbound>,
    output: &Outbox,
) -> Response {
    let turn = routing::complete(session, message, host);
    tokio::pin!(turn);
    loop {
        tokio::select! {
            biased;
            incoming = input.recv() => match incoming {
                Some(Inbound::Response {id, result}) => {
                    if host.answer(id, &result).is_break() {
                        if host.continuation.appending() {
                            break turn.await;
                        }
                        break host.cancelled_response();
                    }
                }
                Some(Inbound::Notification { method, params }) if method == crate::project::STOP_METHOD => {
                    if let Some(card) = params["callId"].as_str() {
                        host.children.stop(card);
                        if let Some(jobs)=&host.jobs {
                            jobs.stop(card).await;
                        }
                    }
                }
                Some(Inbound::Notification { method, params })
                    if method == "session/cancel" && params["sessionId"] == host.id => {
                        if host.continuation.appending() {
                            break turn.await;
                        }
                        break host.cancelled_response();
                    }
                Some(Inbound::Request { id, method, params }) => {
                    let result = if method == steer::METHOD {
                        host.queue(params)
                    } else {
                        Err(out::failure("Wait for the current turn to finish"))
                    };
                    output.respond(&id, result).map_err(|_| wire::Error::internal_error())?;
                }
                None => break Err(wire::Error::internal_error()),
                _ => {}
            },
            result = &mut turn => break result,
        }
    }
}
