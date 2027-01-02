use std::{sync::Arc, time::Duration};

use {
    async_trait::async_trait,
    moonkit_llm::{
        AgentToolControls, ChatMessage, CompactionConfig, CompletionResponse, LlmProvider,
        ProviderAttemptEvent, ProviderIdentity, ToolCall, ToolMode, ToolRegistryMode, Usage,
    },
    serde_json::Value,
};

use crate::Result;

/// A foreground stream or an explicit background completion.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Delivery {
    #[default]
    Stream,
    Complete,
}

/// Host-selected inputs for a single run. Only add destinations approved for
/// this session and its data. Each request also goes through Host::before_llm_call.
pub struct Turn {
    pub provider: Arc<dyn LlmProvider>,
    pub fallbacks: Vec<Arc<dyn LlmProvider>>,
    pub messages: Vec<ChatMessage>,
    /// OpenAI function wrappers or Moltis function definitions.
    pub tools: Vec<Value>,
    pub controls: AgentToolControls,
    pub tool_mode: ToolMode,
    pub registry_mode: ToolRegistryMode,
    /// LLM-backed modes explicitly opt in to a private summary request to
    /// the same destination unless [Host::summary_provider] authorizes another.
    /// max_summary_tokens is an approximate output cap (four bytes per token).
    pub compaction: CompactionConfig,
    pub circuits: crate::CircuitBreakers,
    pub delivery: Delivery,
    pub limits: AgentLoopLimits,
}

impl Turn {
    #[must_use]
    pub fn new(provider: Arc<dyn LlmProvider>, messages: Vec<ChatMessage>) -> Self {
        Self {
            provider,
            fallbacks: Vec::new(),
            messages,
            tools: Vec::new(),
            controls: AgentToolControls::default(),
            tool_mode: ToolMode::Auto,
            registry_mode: ToolRegistryMode::Full,
            compaction: CompactionConfig::default(),
            circuits: crate::CircuitBreakers::default(),
            delivery: Delivery::Stream,
            limits: AgentLoopLimits::default(),
        }
    }

    /// In slot order, as a saved run refers to them.
    pub(crate) fn destinations(&self) -> impl Iterator<Item = &Arc<dyn LlmProvider>> {
        std::iter::once(&self.provider).chain(&self.fallbacks)
    }
}

/// Limits apply across all providers in this turn.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct AgentLoopLimits {
    /// Lazy discovery allows three times this many iterations.
    pub max_iterations: usize,
    pub max_auto_continues: usize,
    pub auto_continue_min_tool_calls: usize,
    pub loop_detector_window: usize,
    pub max_tool_result_bytes: usize,
    pub max_parallel_tools: usize,
    /// Retry budget for requests confirmed unsent by the transport.
    /// Ambiguous delivery always stops, even with an unused budget.
    pub max_server_retries: u8,
    /// Separate budget for explicit rate-limit rejections.
    pub max_rate_limit_retries: u8,
    pub timeout: Option<Duration>,
    pub tool_timeout: Option<Duration>,
}

impl Default for AgentLoopLimits {
    fn default() -> Self {
        Self {
            max_iterations: 25,
            max_auto_continues: 2,
            auto_continue_min_tool_calls: 3,
            loop_detector_window: 2,
            max_tool_result_bytes: 50_000,
            max_parallel_tools: 8,
            max_server_retries: 1,
            max_rate_limit_retries: 10,
            timeout: None,
            tool_timeout: None,
        }
    }
}

/// Completed turn. The private history retains tool metadata and reasoning
/// for the answering destination. Sanitize it with [crate::portable_history]
/// before transferring to another authorized destination.
#[derive(Debug)]
pub struct AgentRunResult {
    pub text: String,
    pub messages: Vec<ChatMessage>,
    pub provider: ProviderIdentity,
    pub iterations: usize,
    pub tool_calls_made: usize,
    pub usage: Usage,
    pub request_usage: Usage,
}

/// Only Allow may dispatch the exact validated call.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Approval {
    Allow,
    Deny(String),
}

/// Result safe to send back to the model. Failures participate in loop detection.
#[derive(Clone, Debug, PartialEq)]
pub enum ToolOutcome {
    Success(Value),
    /// Explicit host-authorized attachment. Never infer an image from
    /// arbitrary shell output, MCP text or a failed tool.
    Image {
        media_type: String,
        data: String,
    },
    Failure(String),
}

/// Decision for a single tool invocation or a single persistence envelope.
/// A block becomes a tool error and leaves the rest of the batch intact.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub enum ToolHookAction {
    #[default]
    Continue,
    Block(String),
    ModifyPayload(Value),
}

/// Read-only execution report. A logical failure carries the original
/// returned value. A dispatch error or timeout has no returned value.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ToolExecution<'a> {
    Success(&'a Value),
    LogicalFailure(&'a Value),
    Error(&'a str),
}

/// The host must use cancellation-safe futures, including killing or otherwise
/// containing child processes on drop. Never block the event callback. Approval
/// and execution may overlap for distinct calls in one model response.
#[async_trait]
pub trait Host: Send + Sync {
    fn event(&self, event: RunnerEvent);

    /// Accept a TextDelta or ThinkingText in stream order. Await capacity
    /// here for a bounded consumer. No further provider frames are pulled
    /// until this completes. Cancellation drops the pending send. Override
    /// this instead of forwarding deltas twice through [Host::event].
    async fn stream_delta(&self, event: RunnerEvent) {
        self.event(event);
    }

    /// Monotonic clock for fallback cooldowns and a saved run's active time.
    fn now(&self) -> std::time::Instant {
        std::time::Instant::now()
    }
    /// Resolve once at least this much time has elapsed. A completed
    /// retry timer satisfies the corresponding provider Retry-After.
    async fn sleep(&self, delay: Duration);

    /// Resolve on cancellation, including cancellation already requested.
    async fn cancelled(&self) {
        std::future::pending().await
    }

    /// Change the conversation once, before the run's first request. Of a
    /// [crate::Past] it holds what the primary may see. A message left as it
    /// is costs nothing, so replace a system message that is there already.
    async fn before_agent_start(&self, _messages: &mut Vec<ChatMessage>) -> Result<()> {
        Ok(())
    }

    /// Remove what the host itself hid in these messages, such as notes in a
    /// prompt. They are from earlier runs, belong to another destination than
    /// the one a request is for, and are already portable. This edits the
    /// request only, so it sees the same message each time. The log, and what
    /// [Self::checkpoint] and the result show, keep the notes. A run without a
    /// [crate::Past] never calls this for a request.
    fn strip_notes(&self, _messages: &mut [ChatMessage]) {}

    /// Authorize this specific destination and optionally edit its request
    /// copy. Return Error::Blocked to stop the entire run.
    async fn before_llm_call(
        &self,
        _provider: &ProviderIdentity,
        _messages: &mut Vec<ChatMessage>,
        _tools: &[Value],
    ) -> Result<()> {
        Ok(())
    }

    /// Called after streaming, before dispatching any tool. A block cannot
    /// retract deltas already delivered.
    async fn after_llm_call(
        &self,
        _provider: &ProviderIdentity,
        _response: &CompletionResponse,
    ) -> Result<()> {
        Ok(())
    }

    /// Runs on visible, validated calls before approval. ModifyPayload
    /// replaces only the arguments. Replacements are coerced, validated
    /// and authorized again. The original model call stays in history.
    async fn before_tool_call(&self, _call: &ToolCall) -> ToolHookAction {
        ToolHookAction::Continue
    }

    async fn approve(&self, _call: &ToolCall) -> Approval {
        Approval::Deny("Tool use is disabled".into())
    }

    /// Additional gate for disclosing a lazy tool schema. The audience is
    /// the registration's minimum trust. This also applies to host-forced
    /// choices. A grant never replaces [Host::approve] on actual calls.
    async fn approve_activation(
        &self,
        _name: &str,
        _source: &crate::ToolSource,
        _audience: crate::ToolAudience,
    ) -> Approval {
        Approval::Allow
    }

    async fn execute(&self, _call: &ToolCall) -> ToolOutcome {
        ToolOutcome::Failure("Tool is unavailable".into())
    }

    /// [Self::execute], with what the host knows about the action itself.
    /// The runner always calls this. Implement it to report a lost reply, or
    /// a failure after the change was made, as [crate::Certainty::Uncertain].
    /// By default every outcome is certain, and only a timeout is not.
    async fn execute_reported(&self, call: &ToolCall) -> crate::ToolReport {
        self.execute(call).await.into()
    }

    /// Observe the actual arguments and outcome in completion order.
    /// Rejections and cancelled executions do not synthesize a report.
    async fn after_tool_call(&self, _call: &ToolCall, _execution: ToolExecution<'_>) {}

    /// Runs in model order for every reply, including rejections. The value
    /// is the entire `{"result": ...}` or `{"error": ...}` envelope. Changes
    /// apply to model history, after the UI receives the execution event.
    /// Blocking or replacing an envelope also drops its image attachment.
    async fn tool_result_persist(&self, _call: &ToolCall, _result: &Value) -> ToolHookAction {
        ToolHookAction::Continue
    }

    /// Observe the cleaned, successful turn before [RunnerEvent::Finished].
    /// For failure and cancellation reporting use the terminal event.
    async fn agent_end(&self, _result: &AgentRunResult) {}

    /// Opt in to runner-managed foreground delegation. Also include
    /// [crate::spawn_agent_schema] in the parent's tool list. Without this
    /// setting the host retains its usual execution path for every tool.
    fn delegation(&self) -> Option<crate::Delegation> {
        None
    }

    /// Called after normal tool approval. Return only a separately authorized
    /// destination, or None to use the exact active parent provider.
    async fn child_provider(
        &self,
        _call: &ToolCall,
        _active: &ProviderIdentity,
    ) -> Result<Option<Arc<dyn LlmProvider>>> {
        Ok(None)
    }

    /// Stop an individual child. The parent also cancels every descendant.
    async fn child_cancelled(&self, _id: &str) {
        std::future::pending().await
    }

    /// Link the namespaced child tool call to its parent spawn before approval.
    fn child_tool(&self, _id: &str, _call: &ToolCall) {}

    /// Child events are isolated from the parent transcript. By default
    /// only tool activity and usage reach the parent's event callback.
    fn child_event(&self, _id: &str, event: RunnerEvent) {
        if matches!(
            event,
            RunnerEvent::ToolCallStart { .. }
                | RunnerEvent::ToolCallEnd { .. }
                | RunnerEvent::ToolCallRejected { .. }
                | RunnerEvent::Usage { .. }
        ) {
            self.event(event);
        }
    }

    /// Gate compaction before any memory or summary work.
    async fn before_compaction(
        &self,
        _active: &ProviderIdentity,
        _messages: &[ChatMessage],
    ) -> Result<()> {
        Ok(())
    }

    /// Opt in only for a session and destination authorized for silent
    /// extraction. Never return a generic filesystem or workspace writer.
    fn memory_writer(&self, _active: &ProviderIdentity) -> Option<&dyn crate::MemoryWriter> {
        None
    }

    /// Resolve an authorized auxiliary destination. None uses the active
    /// provider. Return an error to prohibit sending a summary request.
    async fn summary_provider(
        &self,
        _active: &ProviderIdentity,
        _requested: Option<&str>,
    ) -> Result<Option<Arc<dyn LlmProvider>>> {
        Ok(None)
    }

    /// Persist the private conversation after a complete tool batch,
    /// interventions and steering, before the next request. Only the
    /// top-level host receives this callback. Errors stop the turn.
    async fn checkpoint(&self, _messages: &[ChatMessage]) -> Result<()> {
        Ok(())
    }

    /// Opt in to saving the run at each step boundary, so [crate::resume]
    /// can continue it in another process. Without a recorder the runner
    /// builds no state. Only the top-level host is asked. With a recorder,
    /// waiting for an approval does not use up the turn's timeout.
    fn run_recorder(&self) -> Option<&dyn crate::RunRecorder> {
        None
    }

    /// Drain queued guidance between iterations.
    async fn steer(&self) -> Vec<String> {
        Vec::new()
    }

    /// Supply a replacement history on overflow, or use Turn::compaction.
    async fn compact(
        &self,
        _messages: &[ChatMessage],
        _context_window: u32,
    ) -> Result<Option<Vec<ChatMessage>>> {
        Ok(None)
    }
}

/// TextDelta is incremental. ProgressText and FinalText replace the current
/// iteration's text. Only Finished terminates the turn.
#[derive(Debug, Clone)]
#[non_exhaustive]
pub enum RunnerEvent {
    Iteration(usize),
    Thinking,
    ThinkingDone,
    Attempt(ProviderAttemptEvent),
    ThinkingText(String),
    TextDelta(String),
    ProgressText(String),
    FinalText(String),
    Usage {
        provider: ProviderIdentity,
        usage: Usage,
    },
    ToolCallStart {
        id: String,
        name: String,
        arguments: Value,
        /// Retained for compatibility. The runner emits None so opaque
        /// continuation state stays inside the private conversation.
        metadata: Option<serde_json::Map<String, Value>>,
    },
    ToolCallEnd {
        id: String,
        name: String,
        success: bool,
        error: Option<String>,
        result: Option<Value>,
    },
    ToolCallRejected {
        id: String,
        name: String,
        arguments: Value,
        error: String,
    },
    RetryingAfterError {
        error: moonkit_llm::Error,
        delay_ms: u64,
    },
    AutoContinue {
        iteration: usize,
        max_iterations: usize,
    },
    LoopInterventionFired {
        stage: u8,
        tool_name: String,
    },
    /// Elapsed time for a single provider request, including network time.
    /// Raw payloads are discarded. Only their count reaches observers.
    RequestTiming {
        provider: ProviderIdentity,
        elapsed: Duration,
        first_delta: Option<Duration>,
        raw_events: usize,
    },
    SubAgentStart {
        id: String,
        task: String,
        model: String,
        depth: usize,
    },
    SubAgentEnd {
        id: String,
        task: String,
        model: String,
        depth: usize,
        iterations: usize,
        tool_calls_made: usize,
        outcome: crate::SubAgentOutcome,
    },
    Compacted,
    Finished(Result<()>),
}
