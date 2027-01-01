use std::{io, num::NonZeroU32, time::Duration};

use {
    moonkit_llm::{ChatMessage, CompletionResponse, StreamEvent, Usage},
    moonkit_provider_setup::local::{DownloadProgress, LocalModelEntry},
    serde::{Deserialize, Serialize, de::DeserializeOwned},
    serde_json::{Map, Value},
    tokio::{
        io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt},
        time::timeout,
    },
};

use super::{Error, Failure, Operation, Profile, Result, Status};

pub(super) const VERSION: u8 = 1;
pub(super) const LIMIT: usize = 8 * 1024 * 1024;
pub(super) const DEADLINE: Duration = Duration::from_secs(30 * 60);

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Request {
    pub version: u8,
    pub profile: Profile,
    pub action: Action,
}

#[derive(Serialize, Deserialize)]
pub(super) enum Action {
    Manage(Operation),
    Prepare(LocalModelEntry),
    Complete(Prompt),
    Stream(Prompt),
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Prompt {
    pub entry: LocalModelEntry,
    pub messages: Vec<ChatMessage>,
    pub tools: Vec<Value>,
}

/// Keep errors and diagnostic payloads private to the inference process.
/// StreamEvent carries non-serializable source errors, hence this wire subset.
#[derive(Serialize, Deserialize)]
pub(super) enum Reply {
    Failed(Failure),
    Status(Status),
    Context(NonZeroU32),
    Progress(DownloadProgress),
    Complete(CompletionResponse),
    Text(String),
    Reasoning(String),
    Begin {
        id: String,
        name: String,
        index: usize,
        metadata: Option<Map<String, Value>>,
    },
    Arguments {
        index: usize,
        delta: String,
    },
    End {
        index: usize,
    },
    Done(Usage),
}

impl Reply {
    pub(super) fn event(self) -> Result<StreamEvent> {
        Ok(match self {
            Self::Text(text) => StreamEvent::Delta(text),
            Self::Reasoning(text) => StreamEvent::ReasoningDelta(text),
            Self::Begin {
                id,
                name,
                index,
                metadata,
            } => StreamEvent::ToolCallStart {
                id,
                name,
                index,
                metadata,
            },
            Self::Arguments { index, delta } => {
                StreamEvent::ToolCallArgumentsDelta { index, delta }
            },
            Self::End { index } => StreamEvent::ToolCallComplete { index },
            Self::Done(usage) => StreamEvent::Done(usage),
            Self::Failed(error) => return Err(error.into()),
            Self::Context(_) | Self::Status(_) | Self::Progress(_) | Self::Complete(_) => {
                return Err(Error::Protocol);
            },
        })
    }
}

pub(super) async fn receive<T: DeserializeOwned>(read: &mut (impl AsyncRead + Unpin)) -> Result<T> {
    let size = read.read_u32().await? as usize;
    if size == 0 || size > LIMIT {
        return Err(Error::Protocol);
    }
    let mut bytes = vec![0; size];
    read.read_exact(&mut bytes).await?;
    Ok(serde_json::from_slice(&bytes)?)
}

struct Buffer(Vec<u8>);

impl io::Write for Buffer {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        if bytes.len() > LIMIT - self.0.len() {
            return Err(io::ErrorKind::InvalidData.into());
        }
        self.0.extend_from_slice(bytes);
        Ok(bytes.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

pub(super) async fn send(
    write: &mut (impl AsyncWrite + Unpin),
    value: &impl Serialize,
) -> Result<()> {
    let mut buffer = Buffer(vec![0; 4]);
    serde_json::to_writer(&mut buffer, value)?;
    let size = (buffer.0.len() - 4) as u32;
    buffer.0[..4].copy_from_slice(&size.to_be_bytes());
    timeout(Duration::from_secs(30), write.write_all(&buffer.0))
        .await
        .map_err(|_| Failure::Timeout)??;
    Ok(())
}
