//! One request on the exact active model, with no inherited history or
//! tools. Never publish partial output or hidden reasoning as the result.
use std::{
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    },
    time::Duration,
};

use {
    moonkit_harness::{Error, Host, RunnerEvent, Turn},
    moonkit_llm::{ChatMessage, CompletionResponse, ProviderIdentity, ToolMode},
    moonkit_provider_setup::CancellationToken,
    serde_json::Value,
};

use super::{super::routing::Revision, Status, Target};

const LIMIT: usize = 16 * 1024;
const TIMEOUT: Duration = Duration::from_secs(120);

struct Unattended {
    stop: CancellationToken,
    revision: Arc<Revision>,
    sent: AtomicBool,
    bytes: AtomicUsize,
}

#[async_trait::async_trait]
impl Host for Unattended {
    fn event(&self, event: RunnerEvent) {
        if let RunnerEvent::TextDelta(text) | RunnerEvent::ThinkingText(text) = event
            && self.bytes.fetch_add(text.len(), Ordering::Relaxed) + text.len() > LIMIT
        {
            self.stop.cancel();
        }
    }

    async fn sleep(&self, delay: Duration) {
        tokio::time::sleep(delay).await;
    }

    async fn cancelled(&self) {
        self.stop.cancelled().await;
    }

    async fn before_llm_call(
        &self,
        _: &ProviderIdentity,
        _: &mut Vec<ChatMessage>,
        tools: &[Value],
    ) -> moonkit_harness::Result<()> {
        if !tools.is_empty() || self.sent.swap(true, Ordering::Relaxed) {
            return Err(Error::Blocked(
                "Only one tool-free request was approved".into(),
            ));
        }
        self.revision.check().await
    }

    async fn after_llm_call(
        &self,
        _: &ProviderIdentity,
        response: &CompletionResponse,
    ) -> moonkit_harness::Result<()> {
        if !response.tool_calls.is_empty() {
            return Err(Error::Blocked("Background tools are disabled".into()));
        }
        Ok(())
    }
}

pub(super) enum Outcome {
    Completed { text: String, tokens: Option<u64> },
    Cancelled,
    Failed,
    Interrupted,
    TimedOut,
    TooLarge,
}

impl Outcome {
    pub(super) fn status(&self) -> Status {
        match self {
            Self::Completed { .. } => Status::Completed,
            Self::Cancelled => Status::Cancelled,
            Self::Failed => Status::Failed,
            Self::Interrupted => Status::Interrupted,
            Self::TimedOut => Status::TimedOut,
            Self::TooLarge => Status::TooLarge,
        }
    }
}

pub(super) async fn run(
    target: Target,
    task: String,
    stop: CancellationToken,
    revision: Arc<Revision>,
) -> Outcome {
    let host = Unattended {
        stop,
        revision,
        sent: AtomicBool::new(false),
        bytes: AtomicUsize::new(0),
    };
    let mut turn = Turn::new(target.provider, vec![
        ChatMessage::system(
            "Answer only the delegated task. No workspace or tool access. Return a concise answer.",
        ),
        ChatMessage::user(task),
    ]);
    turn.tool_mode = ToolMode::Off;
    turn.limits.max_iterations = 1;
    turn.limits.max_auto_continues = 0;
    turn.limits.max_server_retries = 0;
    turn.limits.max_rate_limit_retries = 0;
    turn.limits.timeout = Some(TIMEOUT);
    let result = moonkit_harness::run(turn, &host).await;
    match result {
        _ if host.bytes.load(Ordering::Relaxed) > LIMIT => Outcome::TooLarge,
        Err(Error::Cancelled) => Outcome::Cancelled,
        Err(Error::Timeout) => Outcome::TimedOut,
        Err(_) => Outcome::Failed,
        Ok(answer) if answer.text.len() > LIMIT => Outcome::TooLarge,
        Ok(answer) => Outcome::Completed {
            text: answer.text,
            tokens: super::super::host::total_tokens(&answer.usage),
        },
    }
}
