//! Keep provider correlation IDs untouched on the wire. Host approval,
//! execution and activity cards share a separate namespace per child.
use std::{
    sync::atomic::{AtomicUsize, Ordering},
    time::{Duration, Instant},
};

use {
    async_trait::async_trait,
    moonkit_llm::{ChatMessage, CompletionResponse, ProviderIdentity, ToolCall},
    serde_json::Value,
};

use {
    super::{Scope, SubAgentOutcome},
    crate::{
        AgentRunResult, Approval, Error, Host, Result, RunnerEvent, ToolExecution, ToolHookAction,
        ToolOutcome, ToolReport,
    },
};

pub(super) struct Observer<'a> {
    scope: &'a Scope<'a>,
    id: &'a str,
    task: &'a str,
    model: String,
    iterations: AtomicUsize,
    calls: AtomicUsize,
    outcome: SubAgentOutcome,
}

impl<'a> Observer<'a> {
    pub fn start(scope: &'a Scope<'a>, id: &'a str, task: &'a str, model: &str) -> Self {
        scope.host.event(RunnerEvent::SubAgentStart {
            id: id.into(),
            task: task.into(),
            model: model.into(),
            depth: scope.depth,
        });
        Self {
            scope,
            id,
            task,
            model: model.into(),
            iterations: AtomicUsize::default(),
            calls: AtomicUsize::default(),
            outcome: SubAgentOutcome::Cancelled,
        }
    }

    pub fn finish(mut self, result: &Result<AgentRunResult>) {
        self.outcome = match result {
            Ok(result) => {
                self.model.clone_from(&result.provider.model);
                self.calls.store(result.tool_calls_made, Ordering::Relaxed);
                SubAgentOutcome::Completed
            },
            Err(Error::Cancelled) => SubAgentOutcome::Cancelled,
            Err(Error::Timeout) => SubAgentOutcome::TimedOut,
            Err(_) => SubAgentOutcome::Failed,
        };
    }
}

impl Drop for Observer<'_> {
    fn drop(&mut self) {
        self.scope.host.event(RunnerEvent::SubAgentEnd {
            id: self.id.into(),
            task: self.task.into(),
            model: std::mem::take(&mut self.model),
            depth: self.scope.depth,
            iterations: self.iterations.load(Ordering::Relaxed),
            tool_calls_made: self.calls.load(Ordering::Relaxed),
            outcome: self.outcome,
        });
    }
}

#[async_trait]
impl Host for Observer<'_> {
    fn event(&self, mut event: RunnerEvent) {
        match &mut event {
            RunnerEvent::Iteration(n) => self.iterations.store(*n, Ordering::Relaxed),
            RunnerEvent::ToolCallStart { id, .. } | RunnerEvent::ToolCallRejected { id, .. } => {
                self.calls.fetch_add(1, Ordering::Relaxed);
                *id = self.scope.id(id);
            },
            RunnerEvent::ToolCallEnd { id, .. } => *id = self.scope.id(id),
            RunnerEvent::Usage { usage, .. } => self
                .scope
                .counters
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .tally
                .usage
                .saturating_add_assign(usage),
            RunnerEvent::Thinking
            | RunnerEvent::ThinkingDone
            | RunnerEvent::Attempt(_)
            | RunnerEvent::ThinkingText(_)
            | RunnerEvent::TextDelta(_)
            | RunnerEvent::ProgressText(_)
            | RunnerEvent::FinalText(_)
            | RunnerEvent::RetryingAfterError { .. }
            | RunnerEvent::AutoContinue { .. }
            | RunnerEvent::LoopInterventionFired { .. }
            | RunnerEvent::RequestTiming { .. }
            | RunnerEvent::SubAgentStart { .. }
            | RunnerEvent::SubAgentEnd { .. }
            | RunnerEvent::Compacted
            | RunnerEvent::Finished(_) => {},
        }
        self.scope.host.child_event(self.id, event);
    }

    fn now(&self) -> Instant {
        self.scope.host.now()
    }

    async fn sleep(&self, delay: Duration) {
        self.scope.host.sleep(delay).await
    }

    async fn cancelled(&self) {
        self.scope.host.child_cancelled(self.id).await
    }

    async fn before_compaction(
        &self,
        id: &ProviderIdentity,
        messages: &[ChatMessage],
    ) -> Result<()> {
        self.scope.host.before_compaction(id, messages).await
    }

    async fn before_agent_start(&self, messages: &mut Vec<ChatMessage>) -> Result<()> {
        self.scope.host.before_agent_start(messages).await
    }

    async fn before_llm_call(
        &self,
        id: &ProviderIdentity,
        messages: &mut Vec<ChatMessage>,
        tools: &[Value],
    ) -> Result<()> {
        self.scope.host.before_llm_call(id, messages, tools).await
    }

    async fn after_llm_call(
        &self,
        id: &ProviderIdentity,
        response: &CompletionResponse,
    ) -> Result<()> {
        self.scope.host.after_llm_call(id, response).await
    }

    async fn before_tool_call(&self, call: &ToolCall) -> ToolHookAction {
        self.scope
            .host
            .before_tool_call(&self.scope.call(call))
            .await
    }

    async fn approve(&self, call: &ToolCall) -> Approval {
        let call = self.scope.call(call);
        self.scope.host.child_tool(self.id, &call);
        self.scope.host.approve(&call).await
    }

    async fn execute(&self, call: &ToolCall) -> ToolOutcome {
        self.scope.host.execute(&self.scope.call(call)).await
    }

    async fn execute_reported(&self, call: &ToolCall) -> ToolReport {
        self.scope
            .host
            .execute_reported(&self.scope.call(call))
            .await
    }

    async fn after_tool_call(&self, call: &ToolCall, execution: ToolExecution<'_>) {
        self.scope
            .host
            .after_tool_call(&self.scope.call(call), execution)
            .await;
    }

    async fn tool_result_persist(&self, call: &ToolCall, result: &Value) -> ToolHookAction {
        self.scope
            .host
            .tool_result_persist(&self.scope.call(call), result)
            .await
    }
}
