//! A provider that records each request before it is sent.

use {
    super::{DriveError, core::Core},
    crate::durable::{AttemptOutcome, Destination, StoreWriter},
    async_trait::async_trait,
    futures_util::StreamExt,
    moonkit_llm::{
        AgentToolControls, ChatMessage, CompletionResponse, Error, EventStream, LlmProvider,
        ModelMetadata, ProviderAttemptEvent, ReasoningEffort, StreamEvent, ToolMode,
        TrackedEventStream, TrackedStreamEvent, Usage,
    },
    serde_json::Value,
    std::{sync::Arc, time::Duration},
};

/// What the answer is for.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Purpose {
    /// The runner takes it in, and its recorder saves it.
    Turn,
    /// Only the next request needs it, as with a summary of old messages.
    Auxiliary,
    /// Part of the tool call that started the child, and not recorded.
    Child,
}

/// One attempt covers everything `inner` does for one request. Retries
/// inside its own client must be of requests that were certainly not sent.
pub(super) struct Recorded<W: StoreWriter> {
    pub inner: Arc<dyn LlmProvider>,
    pub destination: Destination,
    pub purpose: Purpose,
    /// From [`saved::scope`](super::saved::scope).
    pub scope: String,
    pub core: Arc<Core<W>>,
}

/// Whether the provider certainly took on no work.
fn refused(error: &Error) -> bool {
    moonkit_harness::Error::from(error.clone()).allows_fallback()
        || matches!(
            error,
            Error::ContextLengthExceeded
                | Error::EmptyToolName
                | Error::Http {
                    status: 400 | 402 | 404 | 405 | 413 | 415 | 422
                }
                | Error::InactiveTool { .. }
                | Error::InvalidRequest(_)
                | Error::UnknownReasoningEffort(_)
                | Error::UnsupportedToolChoice { .. }
                | Error::UnsupportedTools { .. }
        )
}

impl<W: StoreWriter> Recorded<W> {
    /// The runner neither retries nor moves on from `Cancelled`, and the
    /// driver finds the cause in [`Core::fail`].
    fn give_up(&self, error: DriveError<W::Error>) -> Error {
        self.core.fail(error);
        Error::Cancelled
    }

    async fn begin(&self) -> Result<u32, Error> {
        let begun = self.core.begin(self.destination.clone()).await;
        begun.map_err(|error| self.give_up(error))
    }

    /// Records a failure before the runner can act on it.
    async fn failed(&self, attempt: u32, error: Error, progressed: bool) -> Error {
        let recorded = if refused(&error) && !progressed {
            self.core.not_accepted(attempt).await
        } else {
            let outcome = AttemptOutcome::Uncertain;
            self.core.end_attempt(attempt, outcome).await
        };
        match recorded {
            Ok(()) => error,
            Err(failure) => self.give_up(failure),
        }
    }

    async fn answered(&self, attempt: u32, usage: &Usage) -> Result<(), Error> {
        match self.purpose {
            Purpose::Turn => {
                self.core.answered(attempt, usage);
                Ok(())
            },
            Purpose::Child => Ok(()),
            Purpose::Auxiliary => {
                let counted = self.core.take_auxiliary(attempt, usage).await;
                counted.map_err(|error| self.give_up(error))
            },
        }
    }
}

#[async_trait]
impl<W: StoreWriter> LlmProvider for Recorded<W> {
    fn name(&self) -> &str {
        self.inner.name()
    }

    fn id(&self) -> &str {
        self.inner.id()
    }

    fn history_scope(&self) -> Option<String> {
        Some(self.scope.clone())
    }

    async fn complete(
        &self,
        messages: &[ChatMessage],
        tools: &[Value],
    ) -> Result<CompletionResponse, Error> {
        self.complete_with_options(messages, tools, &AgentToolControls::default())
            .await
    }

    async fn complete_with_options(
        &self,
        messages: &[ChatMessage],
        tools: &[Value],
        options: &AgentToolControls,
    ) -> Result<CompletionResponse, Error> {
        self.complete_with_options_tracked(messages, tools, options, &mut |_| {})
            .await
    }

    async fn complete_with_options_tracked(
        &self,
        messages: &[ChatMessage],
        tools: &[Value],
        options: &AgentToolControls,
        on_attempt: &mut (dyn FnMut(ProviderAttemptEvent) + Send),
    ) -> Result<CompletionResponse, Error> {
        if self.purpose == Purpose::Child {
            return self
                .inner
                .complete_with_options_tracked(messages, tools, options, on_attempt)
                .await;
        }
        let attempt = self.begin().await?;
        let answer = self
            .inner
            .complete_with_options_tracked(messages, tools, options, on_attempt)
            .await;
        let response = match answer {
            Ok(response) => response,
            Err(error) => return Err(self.failed(attempt, error, false).await),
        };
        self.answered(attempt, &response.usage).await?;
        Ok(response)
    }

    fn supports_tools(&self) -> bool {
        self.inner.supports_tools()
    }

    fn context_window(&self) -> u32 {
        self.inner.context_window()
    }

    fn supports_vision(&self) -> bool {
        self.inner.supports_vision()
    }

    fn tool_mode(&self) -> Option<ToolMode> {
        self.inner.tool_mode()
    }

    fn stream(&self, messages: Vec<ChatMessage>) -> EventStream<'_> {
        self.stream_with_tools(messages, Vec::new())
    }

    fn stream_with_tools(&self, messages: Vec<ChatMessage>, tools: Vec<Value>) -> EventStream<'_> {
        self.stream_with_tools_and_options(messages, tools, AgentToolControls::default())
    }

    fn stream_with_tools_and_options(
        &self,
        messages: Vec<ChatMessage>,
        tools: Vec<Value>,
        options: AgentToolControls,
    ) -> EventStream<'_> {
        let events = self.stream_with_tools_and_options_tracked(messages, tools, options);
        Box::pin(events.filter_map(async |event| match event {
            TrackedStreamEvent::Attempt(_) => None,
            TrackedStreamEvent::Event(event) => Some(event),
        }))
    }

    fn stream_with_tools_and_options_tracked(
        &self,
        messages: Vec<ChatMessage>,
        tools: Vec<Value>,
        options: AgentToolControls,
    ) -> TrackedEventStream<'_> {
        if self.purpose == Purpose::Child {
            return self
                .inner
                .stream_with_tools_and_options_tracked(messages, tools, options);
        }
        Box::pin(async_stream::stream! {
            let attempt = match self.begin().await {
                Ok(attempt) => attempt,
                Err(error) => {
                    yield TrackedStreamEvent::Event(StreamEvent::Error(error));
                    return;
                },
            };
            let mut events = self
                .inner
                .stream_with_tools_and_options_tracked(messages, tools, options);
            let mut progressed = false;
            let error = loop {
                let event = match events.next().await {
                    None => break Error::UnexpectedEof,
                    Some(TrackedStreamEvent::Event(StreamEvent::Error(error))) => break error,
                    Some(event) => event,
                };
                if let TrackedStreamEvent::Event(event) = &event {
                    progressed = true;
                    if let StreamEvent::Done(usage) = event {
                        if let Err(error) = self.answered(attempt, usage).await {
                            yield TrackedStreamEvent::Event(StreamEvent::Error(error));
                            return;
                        }
                        yield TrackedStreamEvent::Event(StreamEvent::Done(usage.clone()));
                        return;
                    }
                }
                yield event;
            };
            drop(events);
            let error = self.failed(attempt, error, progressed).await;
            yield TrackedStreamEvent::Event(StreamEvent::Error(error));
        })
    }

    fn reasoning_effort(&self) -> Option<ReasoningEffort> {
        self.inner.reasoning_effort()
    }

    fn with_reasoning_effort(
        self: Arc<Self>,
        effort: ReasoningEffort,
    ) -> Option<Arc<dyn LlmProvider>> {
        let inner = self.inner.clone().with_reasoning_effort(effort)?;
        Some(Arc::new(Self {
            inner,
            destination: self.destination.clone(),
            purpose: self.purpose,
            scope: self.scope.clone(),
            core: self.core.clone(),
        }))
    }

    async fn probe(&self) -> Result<(), Error> {
        self.inner.probe().await
    }

    fn probe_timeout(&self) -> Duration {
        self.inner.probe_timeout()
    }

    async fn check_availability(&self) -> Result<(), Error> {
        self.inner.check_availability().await
    }

    async fn model_metadata(&self) -> Result<ModelMetadata, Error> {
        self.inner.model_metadata().await
    }
}
