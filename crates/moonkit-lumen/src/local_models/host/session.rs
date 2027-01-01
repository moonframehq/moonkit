use std::time::Duration;

use {
    futures_util::StreamExt,
    moonkit_llm::{Error as LlmError, LlmProvider, StreamEvent},
    moonkit_provider_setup::{CancellationToken, Error as SetupError},
    tokio::{
        io::AsyncReadExt,
        net::{UnixStream, unix::OwnedWriteHalf},
        time::timeout,
    },
};

use {
    super::{Action, Error, Failure, Profile, Reply, Result},
    crate::local_models::wire::{self, Prompt, Request},
};

pub(super) async fn handle(
    socket: UnixStream,
    profile: Profile,
    dispatch: impl AsyncFnOnce(Action, &mut OwnedWriteHalf, &CancellationToken) -> Result<Reply>,
) -> Result<()> {
    let (mut rx, mut tx) = socket.into_split();
    let request: Request = timeout(Duration::from_secs(10), wire::receive(&mut rx))
        .await
        .map_err(|_| Failure::Timeout)??;
    if request.version != wire::VERSION || request.profile != profile {
        return Err(Error::Protocol);
    }
    let cancel = CancellationToken::new();
    let _guard = cancel.clone().drop_guard();
    let reply = tokio::select! {
        biased;
        // Either EOF or an extra byte ends this one-request connection.
        _ = rx.read_u8() => { cancel.cancel(); return Ok(()); }
        result = timeout(wire::DEADLINE, dispatch(request.action, &mut tx, &cancel)) => {
            match result {
                Ok(Ok(reply)) => reply,
                Ok(Err(error)) => Reply::Failed(failure(error)),
                Err(_) => { cancel.cancel(); Reply::Failed(Failure::Timeout) },
            }
        }
    };
    wire::send(&mut tx, &reply).await
}

fn failure(error: Error) -> Failure {
    match error {
        Error::Rejected(reason) => reason,
        Error::Setup(SetupError::InvalidLocalModel | SetupError::UnknownLocalModel) => {
            Failure::Invalid
        },
        Error::Setup(SetupError::Cancelled) => Failure::Cancelled,
        Error::Setup(SetupError::BackendUnavailable) => Failure::Backend,
        Error::Setup(SetupError::InsufficientMemory { .. }) => Failure::Memory,
        Error::Setup(
            SetupError::Hub(_) | SetupError::HubStatus(_) | SetupError::InvalidCatalog,
        ) => Failure::Download,
        Error::Setup(SetupError::Cache(e)) if e.kind() == std::io::ErrorKind::StorageFull => {
            Failure::Capacity
        },
        Error::Setup(SetupError::Cache(_) | SetupError::InvalidWeights) => Failure::Cache,
        Error::Setup(SetupError::AccessDenied) => Failure::Missing,
        Error::Setup(SetupError::LocalHost(error))
            if matches!(
                error.downcast_ref::<moonkit_local::Error>(),
                Some(moonkit_local::Error::Busy)
            ) =>
        {
            Failure::Busy
        },
        Error::Io(_)
        | Error::Codec(_)
        | Error::Path(_)
        | Error::Privacy(_)
        | Error::Startup(_)
        | Error::Setup(_)
        | Error::Protocol => Failure::Inference,
    }
}

pub(super) fn inference_error(error: LlmError) -> Failure {
    #[allow(
        clippy::wildcard_enum_match_arm,
        reason = "Map unknown inference failures to a public error without details"
    )]
    match error {
        LlmError::ContextLengthExceeded => Failure::Context,
        LlmError::ContextLengthInterrupted => Failure::ContextInterrupted,
        LlmError::UnexpectedEof => Failure::Interrupted,
        LlmError::Timeout => Failure::Timeout,
        LlmError::Cancelled => Failure::Cancelled,
        LlmError::Unavailable => Failure::Backend,
        LlmError::ModelNotFound => Failure::Missing,
        _ => Failure::Inference,
    }
}

pub(super) async fn stream(
    provider: &dyn LlmProvider,
    prompt: Prompt,
    tx: &mut OwnedWriteHalf,
) -> Result<Reply> {
    let mut events = provider.stream_with_tools(prompt.messages, prompt.tools);
    while let Some(event) = events.next().await {
        let frame = match event {
            StreamEvent::Delta(delta) => Reply::Text(delta),
            StreamEvent::ReasoningDelta(delta) => Reply::Reasoning(delta),
            StreamEvent::ToolCallStart {
                id,
                name,
                index,
                metadata,
            } => Reply::Begin {
                id,
                name,
                index,
                metadata,
            },
            StreamEvent::ToolCallArgumentsDelta { index, delta } => {
                Reply::Arguments { index, delta }
            },
            StreamEvent::ToolCallComplete { index } => Reply::End { index },
            StreamEvent::Done(usage) => return Ok(Reply::Done(usage)),
            StreamEvent::Error(error) => return Err(inference_error(error).into()),
            StreamEvent::ProviderRaw(_) => continue,
        };
        wire::send(tx, &frame).await?;
    }
    Err(Failure::Interrupted.into())
}
