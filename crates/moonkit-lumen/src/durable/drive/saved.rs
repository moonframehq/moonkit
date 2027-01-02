//! What the driver puts in the payloads the rest of this module carries
//! without reading.

use {
    crate::durable::{Entry, Failure, Kept, KeptKind, Payload, ToolResult},
    moonkit_harness::{AgentRunResult, RunState, SettledTool, StateError, ToolIntent, Transcript},
    moonkit_llm::{ProviderIdentity, Usage},
    serde::{Deserialize, Serialize, de::DeserializeOwned},
};

/// Intents, results, log records and answers.
const FORMAT: u32 = 1;

/// A checkpoint's version says which of these it holds.
const START: u32 = 1;
const RUNNER: u32 = 2;
const END: u32 = 3;

/// A saved payload that this build cannot use. It quotes nothing from it.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum SavedError {
    #[error("Saved run data has the unknown version {0}")]
    Version(u32),
    #[error("Saved run data is damaged")]
    Damaged,
    #[error(transparent)]
    Runner(#[from] StateError),
}

type Result<T> = std::result::Result<T, SavedError>;

/// The answer of a completed run, without its history.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FinalAnswer {
    pub text: String,
    pub provider: ProviderIdentity,
    pub iterations: usize,
    pub tool_calls_made: usize,
    /// What led to this answer, children included. A summary that a crash lost
    /// and that was made again counts once here. [`Run::usage`] has both, but
    /// not the children.
    ///
    /// [`Run::usage`]: crate::durable::Run::usage
    pub usage: Usage,
    /// What the last request used.
    pub request_usage: Usage,
}

impl FinalAnswer {
    /// Reads the payload of [`Answer::Kept`](crate::durable::Answer::Kept).
    pub fn read(payload: &Payload) -> Result<Self> {
        decode(payload)
    }

    pub(super) fn save(&self) -> Result<Payload> {
        encode(FORMAT, self)
    }
}

/// Tells a destination from every other by its account as well as by its own
/// history scope. One whose account is unknown equals nothing but itself.
pub(super) fn scope(account: Option<&str>, inner: Option<&str>) -> String {
    let Some(account) = account else {
        return format!("unknown:{}", uuid::Uuid::new_v4());
    };
    let inner = inner.map_or_else(|| "-".to_owned(), |inner| format!("+{inner}"));
    // The length keeps one part from running into the next.
    format!("{}:{account}{inner}", account.len())
}

/// Names the log of a conversation up to some head, to read it again and to
/// continue it.
pub(super) fn log(transcript: &Transcript) -> Result<Payload> {
    Ok(Payload::new(FORMAT, transcript.to_vec()?))
}

pub(super) fn read_log(payload: &Payload) -> Result<Transcript> {
    Ok(Transcript::from_slice(ours(payload)?)?)
}

/// What `transcript` adds to the log, one entry for each record.
pub(super) fn records(transcript: &Transcript) -> Vec<Payload> {
    let changes = transcript.changes().iter();
    let records = changes.map(|record| Payload::new(FORMAT, record.bytes()));
    records.collect()
}

/// The runner's records in `entries`.
pub(super) fn read_records(entries: &[Entry]) -> Result<Vec<&[u8]>> {
    entries.iter().map(|entry| ours(&entry.history)).collect()
}

/// Where a run continues.
pub(super) enum Step {
    /// Nothing was answered yet, so the runner has no state.
    Start,
    /// The bytes of a [`RunState`] whose conversation is in the log.
    Runner(Vec<u8>),
    /// Everything was sent and run. Only the finish is missing.
    End(End),
}

/// The end of a run, saved with its last response so that a crash before the
/// finish needs no further request.
#[derive(Clone, Serialize, Deserialize)]
pub(super) enum End {
    Completed(Box<FinalAnswer>),
    Failed(Failure),
}

impl End {
    pub fn completed(result: AgentRunResult) -> Self {
        let AgentRunResult {
            text,
            messages: _,
            provider,
            iterations,
            tool_calls_made,
            usage,
            request_usage,
        } = result;
        Self::Completed(Box::new(FinalAnswer {
            text,
            provider,
            iterations,
            tool_calls_made,
            usage,
            request_usage,
        }))
    }

    pub fn save(&self) -> Result<Payload> {
        encode(END, self)
    }
}

impl Step {
    pub fn start() -> Payload {
        Payload::new(START, Vec::new())
    }

    pub fn runner(state: &RunState<'_>) -> Result<Payload> {
        Ok(Payload::new(RUNNER, state.to_step()?))
    }

    pub fn read(payload: &Payload) -> Result<Self> {
        match payload.version {
            START => Ok(Self::Start),
            RUNNER => Ok(Self::Runner(payload.bytes.clone())),
            END => Ok(Self::End(json(payload)?)),
            unknown => Err(SavedError::Version(unknown)),
        }
    }
}

pub(super) fn intent(intent: &ToolIntent<'_>) -> Result<Payload> {
    Ok(Payload::new(FORMAT, intent.to_vec()?))
}

pub(super) fn read_intent(payload: &Payload) -> Result<ToolIntent<'static>> {
    Ok(ToolIntent::from_slice(ours(payload)?)?)
}

pub(super) fn result(settled: &SettledTool<'_>) -> Result<ToolResult> {
    let payload = Payload::new(FORMAT, settled.to_vec()?);
    if settled.error().is_some() {
        return Ok(ToolResult::Failure(payload));
    }
    Ok(ToolResult::Success(payload))
}

/// Only for a call whose state says that it has a result.
pub(super) fn read_result(kept: &Kept) -> Result<SettledTool<'static>> {
    match kept.header.kind {
        KeptKind::Success | KeptKind::Failure => {},
        KeptKind::Intent => return Err(SavedError::Damaged),
    }
    Ok(SettledTool::from_slice(ours(&kept.payload)?)?)
}

/// For an action whose call is gone, so nobody reads its result.
pub(super) fn unread_result() -> ToolResult {
    ToolResult::Success(Payload::new(0, Vec::new()))
}

fn encode(version: u32, value: &impl Serialize) -> Result<Payload> {
    let bytes = serde_json::to_vec(value).map_err(|_| SavedError::Damaged)?;
    Ok(Payload::new(version, bytes))
}

fn ours(payload: &Payload) -> Result<&[u8]> {
    if payload.version != FORMAT {
        return Err(SavedError::Version(payload.version));
    }
    Ok(&payload.bytes)
}

fn decode<T: DeserializeOwned>(payload: &Payload) -> Result<T> {
    ours(payload)?;
    json(payload)
}

// The decoder's own message can quote private text.
fn json<T: DeserializeOwned>(payload: &Payload) -> Result<T> {
    serde_json::from_slice(&payload.bytes).map_err(|_| SavedError::Damaged)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_scope_equals_only_the_same_account_and_scope() {
        let same = scope(Some("home"), Some("api"));
        assert_eq!(scope(Some("home"), Some("api")), same);
        for (account, inner) in [
            (Some("work"), Some("api")),
            (Some("home"), Some("other")),
            (Some("home"), None),
            (Some("home+"), Some("api")),
            (Some("home+api"), None),
            (None, Some("api")),
        ] {
            assert_ne!(scope(account, inner), same, "{account:?} {inner:?}");
        }
        assert_ne!(scope(Some("home"), None), scope(Some("home"), Some("")));
        assert_ne!(scope(None, Some("api")), scope(None, Some("api")));
    }
}
