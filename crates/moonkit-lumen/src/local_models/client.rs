use std::{num::NonZeroU32, sync::Arc};

use {
    moonkit_llm::{
        ChatMessage, CompletionResponse, Error as LlmError, EventStream, LlmProvider, StreamEvent,
    },
    moonkit_provider_setup::{
        CancellationToken,
        local::{Backend, DownloadProgress, LocalModelEntry},
    },
    serde_json::Value,
    tokio::{
        net::UnixStream,
        time::{Instant, timeout, timeout_at},
    },
};

use super::{
    Error, Failure, Operation, Profile, Result, Status, socket, validate,
    wire::{self, Action, Prompt, Reply, Request},
};

async fn request(profile: Profile, action: Action) -> Result<UnixStream> {
    let mut stream = socket::connect(profile).await?;
    wire::send(&mut stream, &Request {
        profile,
        version: wire::VERSION,
        action,
    })
    .await?;
    Ok(stream)
}

pub(crate) async fn manage(
    profile: &str,
    operation: Operation,
    cancel: &CancellationToken,
    mut progress: impl FnMut(DownloadProgress),
) -> Result<Status> {
    let profile = Profile::parse(profile)?;
    let task = async {
        let mut stream = request(profile, Action::Manage(operation)).await?;
        loop {
            match wire::receive::<Reply>(&mut stream).await? {
                Reply::Progress(event) => progress(event),
                Reply::Status(status) => return Ok(status),
                Reply::Failed(error) => return Err(error.into()),
                Reply::Context(_)
                | Reply::Complete(_)
                | Reply::Text(_)
                | Reply::Reasoning(_)
                | Reply::Begin { .. }
                | Reply::Arguments { .. }
                | Reply::End { .. }
                | Reply::Done(_) => return Err(Error::Protocol),
            }
        }
    };
    tokio::select! {
        biased;
        () = cancel.cancelled() => Err(Failure::Cancelled.into()),
        result = timeout(wire::DEADLINE, task) => result.map_err(|_| Failure::Timeout)?,
    }
}

/// Only prepare an actual turn. No prompts or tools cross the socket here.
/// A custom GGUF can have a much smaller window than the catalog default.
pub(crate) async fn prepare(
    profile: &str,
    provider_id: &str,
    entry: &LocalModelEntry,
) -> Result<Arc<dyn LlmProvider>> {
    let profile = identity(profile, provider_id, entry)?;
    let mut stream = request(profile, Action::Prepare(entry.clone())).await?;
    let reply = timeout(wire::DEADLINE, wire::receive(&mut stream))
        .await
        .map_err(|_| Failure::Timeout)??;
    prepared(profile, provider_id, entry, reply)
}

fn identity(profile: &str, provider_id: &str, entry: &LocalModelEntry) -> Result<Profile> {
    validate(entry)?;
    if provider_id.is_empty() {
        return Err(Failure::Invalid.into());
    }
    Profile::parse(profile)
}

fn prepared(
    profile: Profile,
    provider_id: &str,
    entry: &LocalModelEntry,
    reply: Reply,
) -> Result<Arc<dyn LlmProvider>> {
    let context = match reply {
        Reply::Context(window) => window,
        Reply::Failed(reason) => return Err(reason.into()),
        Reply::Status(_)
        | Reply::Progress(_)
        | Reply::Complete(_)
        | Reply::Text(_)
        | Reply::Reasoning(_)
        | Reply::Begin { .. }
        | Reply::Arguments { .. }
        | Reply::End { .. }
        | Reply::Done(_) => return Err(Error::Protocol),
    };
    Ok(Arc::new(Remote {
        profile,
        name: provider_id.to_owned(),
        entry: entry.clone(),
        context,
    }))
}

/// Test fixture for settings checks that cannot start an inference host.
#[cfg(test)]
pub(crate) fn resolve(
    profile: &str,
    provider_id: &str,
    entry: &LocalModelEntry,
) -> Result<Arc<dyn LlmProvider>> {
    let profile = identity(profile, provider_id, entry)?;
    let window = NonZeroU32::new(2048).ok_or(Error::Protocol)?;
    prepared(profile, provider_id, entry, Reply::Context(window))
}

struct Remote {
    profile: Profile,
    name: String,
    entry: LocalModelEntry,
    context: NonZeroU32,
}

fn llm_error(error: Error) -> LlmError {
    match error {
        Error::Rejected(Failure::Context) => LlmError::ContextLengthExceeded,
        Error::Rejected(Failure::ContextInterrupted) => LlmError::ContextLengthInterrupted,
        Error::Rejected(Failure::Missing) => LlmError::ModelNotFound,
        Error::Rejected(Failure::Timeout) => LlmError::Timeout,
        Error::Rejected(Failure::Cancelled) => LlmError::Cancelled,
        Error::Rejected(Failure::Interrupted) => LlmError::UnexpectedEof,
        Error::Rejected(Failure::Busy | Failure::Backend) => LlmError::Unavailable,
        Error::Rejected(reason) => LlmError::InvalidRequest(reason.to_string()),
        Error::Io(e) if e.kind() == std::io::ErrorKind::UnexpectedEof => LlmError::UnexpectedEof,
        other @ (Error::Io(_)
        | Error::Codec(_)
        | Error::Path(_)
        | Error::Privacy(_)
        | Error::Startup(_)
        | Error::Setup(_)
        | Error::Protocol) => LlmError::Transport(Arc::new(other)),
    }
}

async fn next(stream: &mut UnixStream, deadline: Instant) -> moonkit_llm::Result<StreamEvent> {
    timeout_at(deadline, wire::receive::<Reply>(stream))
        .await
        .map_err(|_| LlmError::Timeout)?
        .and_then(Reply::event)
        .map_err(llm_error)
}

#[async_trait::async_trait]
impl LlmProvider for Remote {
    fn name(&self) -> &str {
        &self.name
    }

    fn id(&self) -> &str {
        self.entry.id()
    }

    fn context_window(&self) -> u32 {
        self.context.get()
    }

    fn supports_tools(&self) -> bool {
        self.entry.backend() == Backend::Gguf
    }

    async fn complete(
        &self,
        messages: &[ChatMessage],
        tools: &[Value],
    ) -> moonkit_llm::Result<CompletionResponse> {
        let prompt = Prompt {
            entry: self.entry.clone(),
            messages: messages.to_owned(),
            tools: tools.to_owned(),
        };
        let mut stream = request(self.profile, Action::Complete(prompt))
            .await
            .map_err(llm_error)?;
        match timeout(wire::DEADLINE, wire::receive(&mut stream))
            .await
            .map_err(|_| LlmError::Timeout)?
            .map_err(llm_error)?
        {
            Reply::Complete(response) => Ok(response),
            Reply::Failed(reason) => Err(llm_error(reason.into())),
            Reply::Status(_)
            | Reply::Context(_)
            | Reply::Progress(_)
            | Reply::Text(_)
            | Reply::Reasoning(_)
            | Reply::Begin { .. }
            | Reply::Arguments { .. }
            | Reply::End { .. }
            | Reply::Done(_) => Err(llm_error(Error::Protocol)),
        }
    }

    fn stream(&self, messages: Vec<ChatMessage>) -> EventStream<'_> {
        self.stream_with_tools(messages, Vec::new())
    }

    fn stream_with_tools(&self, messages: Vec<ChatMessage>, tools: Vec<Value>) -> EventStream<'_> {
        let prompt = Prompt {
            entry: self.entry.clone(),
            messages,
            tools,
        };
        let profile = self.profile;
        Box::pin(async_stream::stream! {
            let mut socket = match request(profile, Action::Stream(prompt)).await {
                Ok(socket) => socket,
                Err(error) => {
                    yield StreamEvent::Error(llm_error(error));
                    return;
                }
            };
            let deadline = Instant::now() + wire::DEADLINE;
            loop {
                let event = next(&mut socket, deadline).await.unwrap_or_else(StreamEvent::Error);
                let last = matches!(event, StreamEvent::Error(_) | StreamEvent::Done(_));
                yield event;
                if last { return; }
            }
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn only_a_rejected_prompt_can_be_compacted_and_retried() -> anyhow::Result<()> {
        for reason in [Failure::Context, Failure::ContextInterrupted] {
            let (mut client, mut server) = UnixStream::pair()?;
            wire::send(&mut server, &Reply::Failed(reason)).await?;
            let received = next(&mut client, Instant::now() + wire::DEADLINE).await;
            assert!(matches!(
                (reason, received),
                (Failure::Context, Err(LlmError::ContextLengthExceeded))
                    | (
                        Failure::ContextInterrupted,
                        Err(LlmError::ContextLengthInterrupted)
                    )
            ));
        }
        Ok(())
    }
}
