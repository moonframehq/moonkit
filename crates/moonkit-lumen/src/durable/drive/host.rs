//! The caller's host with every step recorded around it.

use {
    super::{
        RunHost,
        core::{Clearance, Core},
        provider::{Purpose, Recorded},
        saved,
    },
    crate::durable::{EffectId, Intent, StoreWriter},
    async_trait::async_trait,
    moonkit_harness::{
        AgentRunResult, Approval, Delegation, Error, Host, MemoryWriter, NextStep, Result,
        RunRecorder, RunState, RunnerEvent, SettledTool, ToolAudience, ToolExecution,
        ToolHookAction, ToolIntent, ToolOutcome, ToolReport, ToolSource, Transcript, Turn,
    },
    moonkit_llm::{ChatMessage, CompletionResponse, LlmProvider, ProviderIdentity, ToolCall},
    serde_json::Value,
    std::{
        sync::Arc,
        time::{Duration, Instant},
    },
};

/// The runner gives the calls of its children ids with this prefix.
const CHILD: &str = "moonkit-child-";

pub(super) struct Recording<'a, W: StoreWriter> {
    inner: &'a dyn RunHost,
    core: &'a Arc<Core<W>>,
    /// The turn's providers, by slot.
    slots: Vec<Supplied>,
}

/// A provider as the caller supplied it.
#[derive(Clone)]
struct Supplied {
    provider: Arc<dyn LlmProvider>,
    scope: String,
}

impl Supplied {
    /// Asks for the account only once, so an unknown one stays itself.
    fn new(host: &dyn RunHost, provider: Arc<dyn LlmProvider>) -> Self {
        let account = host.account(&provider);
        let scope = saved::scope(account.as_deref(), provider.history_scope().as_deref());
        Self { provider, scope }
    }

    fn is(&self, id: &ProviderIdentity) -> bool {
        self.provider.name() == id.provider && self.provider.id() == id.model
    }

    fn recorded<W: StoreWriter>(
        self,
        host: &dyn RunHost,
        core: &Arc<Core<W>>,
        purpose: Purpose,
    ) -> Arc<dyn LlmProvider> {
        Arc::new(Recorded {
            destination: host.destination(self.provider.as_ref()),
            inner: self.provider,
            purpose,
            scope: self.scope,
            core: core.clone(),
        })
    }
}

impl<'a, W: StoreWriter> Recording<'a, W> {
    /// Puts the recorded providers into `turn` in place of the caller's.
    pub fn new(inner: &'a dyn RunHost, core: &'a Arc<Core<W>>, turn: &mut Turn) -> Self {
        let mut slots = Vec::new();
        for slot in std::iter::once(&mut turn.provider).chain(&mut turn.fallbacks) {
            let supplied = Supplied::new(inner, slot.clone());
            *slot = supplied.clone().recorded(inner, core, Purpose::Turn);
            slots.push(supplied);
        }
        Self { inner, core, slots }
    }

    /// The caller's own provider behind `active`.
    fn supplied(&self, active: &ProviderIdentity) -> Result<Option<Supplied>> {
        let mut same = self.slots.iter().filter(|slot| slot.is(active));
        let found = same.next().cloned();
        if same.next().is_some() {
            // Two accounts of one model. Only the caller can tell them apart.
            return Err(Error::Blocked("the provider must be chosen".into()));
        }
        Ok(found)
    }
}

#[async_trait]
impl<W: StoreWriter> RunRecorder for Recording<'_, W> {
    async fn record(&self, state: &RunState<'_>) -> Result<()> {
        let recorded = match state.next_step() {
            NextStep::CallModel => self.core.take_step(state).await,
            NextStep::RunTools(_) => self.core.take_batch(state).await,
        };
        recorded.map_err(|error| self.core.fail(error))
    }

    async fn tool_intended(&self, intent: &ToolIntent<'_>) -> Result<()> {
        let policy = self.inner.policy(&super::effective(intent));
        let evidence = saved::intent(intent).map_err(|error| self.core.fail(error.into()))?;
        let record = Intent {
            effect: EffectId::random(),
            action: policy.action,
            replay: policy.replay,
            evidence,
        };
        let intended = self.core.intend(record, intent).await;
        match intended.map_err(|error| self.core.fail(error))? {
            Clearance::Start => Ok(()),
            Clearance::Stopped => Err(Error::Cancelled),
        }
    }

    async fn tool_settled(&self, settled: &SettledTool<'_>) -> Result<()> {
        let recorded = self.core.settle(settled).await;
        recorded.map_err(|error| self.core.fail(error))
    }

    fn accepts_uncertain(&self, call: &ToolCall) -> bool {
        self.core.replays(&call.id)
    }

    fn finished(&self, transcript: &Transcript) {
        if let Err(error) = self.core.finished(transcript) {
            self.core.fail(error);
        }
    }
}

#[async_trait]
impl<W: StoreWriter> Host for Recording<'_, W> {
    fn run_recorder(&self) -> Option<&dyn RunRecorder> {
        Some(self)
    }

    /// A stopped run drops its request or its wait at once, but lets calls
    /// that are running end, so that their outcomes stay certain.
    async fn cancelled(&self) {
        let mut signal = self.core.signal.subscribe();
        tokio::select! {
            () = self.inner.cancelled() => {},
            // The sender lives as long as this host.
            _ = signal.wait_for(|signal| signal.stopped && signal.running == 0) => {},
        }
    }

    /// Kept only for a request of the run's own. Children and summaries have
    /// none open when they get here.
    async fn after_llm_call(
        &self,
        provider: &ProviderIdentity,
        response: &CompletionResponse,
    ) -> Result<()> {
        if let Some(open) = &mut self.core.live().attempt {
            open.response = Some(response.clone());
        }
        self.inner.after_llm_call(provider, response).await
    }

    async fn checkpoint(&self, messages: &[ChatMessage]) -> Result<()> {
        self.inner.checkpoint(messages).await
    }

    async fn steer(&self) -> Vec<String> {
        let mut texts = Vec::new();
        let mut ids = Vec::new();
        for guidance in self.inner.guidance().await {
            ids.push(guidance.id);
            texts.push(guidance.text);
        }
        self.core.live().steering = ids;
        texts
    }

    /// A child's requests belong to the call that started it, which is
    /// recorded as one action. Its cooldowns are shared with the run's.
    async fn child_provider(
        &self,
        call: &ToolCall,
        active: &ProviderIdentity,
    ) -> Result<Option<Arc<dyn LlmProvider>>> {
        if let Some(provider) = self.inner.child_provider(call, active).await? {
            let chosen = Supplied::new(self.inner, provider);
            let child = chosen.recorded(self.inner, self.core, Purpose::Child);
            return Ok(Some(child));
        }
        if call.id.starts_with(CHILD) {
            return Ok(None);
        }
        let supplied = self.supplied(active)?;
        Ok(supplied.map(|slot| slot.recorded(self.inner, self.core, Purpose::Child)))
    }

    async fn summary_provider(
        &self,
        active: &ProviderIdentity,
        requested: Option<&str>,
    ) -> Result<Option<Arc<dyn LlmProvider>>> {
        let chosen = match self.inner.summary_provider(active, requested).await? {
            Some(provider) => Some(Supplied::new(self.inner, provider)),
            None => self.supplied(active)?,
        };
        let chosen = chosen.ok_or_else(|| Error::Blocked("no provider for a summary".into()))?;
        Ok(Some(chosen.recorded(
            self.inner,
            self.core,
            Purpose::Auxiliary,
        )))
    }

    /// The memory pass has tools of its own, which nothing here records.
    fn memory_writer(&self, _: &ProviderIdentity) -> Option<&dyn MemoryWriter> {
        None
    }

    // The rest goes straight through.

    fn event(&self, event: RunnerEvent) {
        self.inner.event(event);
    }

    async fn stream_delta(&self, event: RunnerEvent) {
        self.inner.stream_delta(event).await;
    }

    fn now(&self) -> Instant {
        self.inner.now()
    }

    async fn sleep(&self, delay: Duration) {
        self.inner.sleep(delay).await;
    }

    async fn before_agent_start(&self, messages: &mut Vec<ChatMessage>) -> Result<()> {
        self.inner.before_agent_start(messages).await
    }

    fn strip_notes(&self, messages: &mut [ChatMessage]) {
        self.inner.strip_notes(messages);
    }

    async fn before_llm_call(
        &self,
        provider: &ProviderIdentity,
        messages: &mut Vec<ChatMessage>,
        tools: &[Value],
    ) -> Result<()> {
        self.inner.before_llm_call(provider, messages, tools).await
    }

    async fn before_tool_call(&self, call: &ToolCall) -> ToolHookAction {
        self.inner.before_tool_call(call).await
    }

    async fn approve(&self, call: &ToolCall) -> Approval {
        self.inner.approve(call).await
    }

    async fn approve_activation(
        &self,
        name: &str,
        source: &ToolSource,
        audience: ToolAudience,
    ) -> Approval {
        self.inner.approve_activation(name, source, audience).await
    }

    async fn execute(&self, call: &ToolCall) -> ToolOutcome {
        self.inner.execute(call).await
    }

    async fn execute_reported(&self, call: &ToolCall) -> ToolReport {
        self.inner.execute_reported(call).await
    }

    async fn after_tool_call(&self, call: &ToolCall, execution: ToolExecution<'_>) {
        self.inner.after_tool_call(call, execution).await;
    }

    async fn tool_result_persist(&self, call: &ToolCall, result: &Value) -> ToolHookAction {
        self.inner.tool_result_persist(call, result).await
    }

    async fn agent_end(&self, result: &AgentRunResult) {
        self.inner.agent_end(result).await;
    }

    fn delegation(&self) -> Option<Delegation> {
        self.inner.delegation()
    }

    async fn child_cancelled(&self, id: &str) {
        self.inner.child_cancelled(id).await;
    }

    fn child_tool(&self, id: &str, call: &ToolCall) {
        self.inner.child_tool(id, call);
    }

    fn child_event(&self, id: &str, event: RunnerEvent) {
        self.inner.child_event(id, event);
    }

    async fn before_compaction(
        &self,
        active: &ProviderIdentity,
        messages: &[ChatMessage],
    ) -> Result<()> {
        self.inner.before_compaction(active, messages).await
    }

    async fn compact(
        &self,
        messages: &[ChatMessage],
        context_window: u32,
    ) -> Result<Option<Vec<ChatMessage>>> {
        self.inner.compact(messages, context_window).await
    }
}
