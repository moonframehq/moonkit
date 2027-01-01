use std::{sync::Arc, time::Duration};

use {
    async_trait::async_trait,
    futures_util::{
        StreamExt,
        stream::{self, BoxStream},
    },
};

use super::{
    AgentToolControls, Error, ReasoningEffort, Result, ToolChoice, ToolMode,
    chat::ChatMessage,
    types::{CompletionResponse, ModelMetadata, Usage},
};

/// Pull-based completion events. Drop to cancel the request.
pub type EventStream<'a> = BoxStream<'a, StreamEvent>;
/// A completion stream including per-attempt identity and failures.
pub type TrackedEventStream<'a> = BoxStream<'a, TrackedStreamEvent>;

/// Concrete provider and model selected for one completion attempt.
#[derive(Debug, Clone, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
pub struct ProviderIdentity {
    pub provider: String,
    pub model: String,
}

impl ProviderIdentity {
    #[must_use]
    pub fn new(provider: impl Into<String>, model: impl Into<String>) -> Self {
        Self {
            provider: provider.into(),
            model: model.into(),
        }
    }
}

/// Lifecycle events for attempts made by a provider wrapper.
#[derive(Debug, Clone)]
pub enum ProviderAttemptEvent {
    Started(ProviderIdentity),
    Failed {
        identity: ProviderIdentity,
        error: Error,
    },
}

/// Event returned by the runner-facing tracked streaming API.
#[derive(Debug, Clone)]
pub enum TrackedStreamEvent {
    Attempt(ProviderAttemptEvent),
    Event(StreamEvent),
}

// ── Stream events ───────────────────────────────────────────────────────────

/// Events emitted during streaming LLM completion.
#[derive(Debug, Clone)]
pub enum StreamEvent {
    /// Text content delta.
    Delta(String),
    /// Raw provider event payload (for debugging API responses).
    ProviderRaw(serde_json::Value),
    /// Reasoning/planning text delta (not user-visible final answer text).
    ReasoningDelta(String),
    /// A tool call has started (content_block_start with tool_use).
    ToolCallStart {
        /// Tool call ID from the provider.
        id: String,
        /// Tool name being called.
        name: String,
        /// Index of this tool call in the response (0-based).
        index: usize,
        /// Private replay data for typed history, including opaque signatures.
        /// Exclude this from public events, logs and tool dispatch.
        metadata: Option<serde_json::Map<String, serde_json::Value>>,
    },
    /// Streaming delta for tool call arguments (JSON fragment).
    ToolCallArgumentsDelta {
        /// Index of the tool call this delta belongs to.
        index: usize,
        /// JSON fragment to append to the arguments.
        delta: String,
    },
    /// A tool call's arguments are complete.
    ToolCallComplete {
        /// Index of the completed tool call.
        index: usize,
    },
    /// Stream completed successfully.
    Done(Usage),
    /// An error occurred.
    Error(Error),
}

/// One model at a provider instance. Each stream must yield deltas as
/// received, then exactly one terminal Done or Error. An EOF alone is
/// incomplete. Dropping the stream must release in-flight work.
/// Implementations must honor supplied schemas and tool controls or fail.
///
/// Return [Error::NotSent] only if inference could not have started. Reserve
/// rejection errors such as [Error::RateLimited] and [Error::ContextLengthExceeded]
/// for proven rejections. Once the provider may have accepted a request,
/// a lost reply is [Error::DeliveryUnknown] even before the first token.
/// Never automatically replay such an attempt or buffered tool calls.
#[async_trait]
pub trait LlmProvider: Send + Sync {
    fn name(&self) -> &str;

    /// Model identifier (e.g. "claude-sonnet-4-20250514", "gpt-4o").
    fn id(&self) -> &str;

    /// Opaque destination discriminator for private history and retry state.
    /// Compare alongside the instance and model IDs. Hosts must still isolate
    /// account changes and authorize transfers. Never include credentials.
    fn history_scope(&self) -> Option<String> {
        None
    }

    async fn complete(
        &self,
        messages: &[ChatMessage],
        tools: &[serde_json::Value],
    ) -> Result<CompletionResponse>;

    async fn complete_with_options(
        &self,
        messages: &[ChatMessage],
        tools: &[serde_json::Value],
        options: &AgentToolControls,
    ) -> Result<CompletionResponse> {
        reject_unsupported_tool_choice(self.name(), options)?;
        if matches!(options.tool_choice, Some(ToolChoice::None)) {
            return self.complete(messages, &[]).await;
        }
        let Some(active) = &options.active_tools else {
            return self.complete(messages, tools).await;
        };
        let filtered: Vec<_> = tools
            .iter()
            .filter(|tool| visible(tool, active))
            .cloned()
            .collect();
        self.complete(messages, &filtered).await
    }

    /// Complete while reporting each concrete provider attempt.
    async fn complete_with_options_tracked(
        &self,
        messages: &[ChatMessage],
        tools: &[serde_json::Value],
        options: &AgentToolControls,
        on_attempt: &mut (dyn FnMut(ProviderAttemptEvent) + Send),
    ) -> Result<CompletionResponse> {
        let identity = ProviderIdentity::new(self.name(), self.id());
        on_attempt(ProviderAttemptEvent::Started(identity.clone()));
        let result = self.complete_with_options(messages, tools, options).await;
        if let Err(error) = &result {
            on_attempt(ProviderAttemptEvent::Failed {
                identity,
                error: error.clone(),
            });
        }
        result
    }

    /// Whether this provider supports tool/function calling.
    /// Defaults to false; providers that handle the `tools` parameter
    /// in `complete()` should override this to return true.
    fn supports_tools(&self) -> bool {
        false
    }

    /// Context window size in tokens for this model.
    /// Used to detect when conversation approaches the limit and trigger auto-compact.
    fn context_window(&self) -> u32 {
        200_000
    }

    /// Whether this provider supports vision (image inputs).
    /// When true, tool results containing images will be sent as multimodal
    /// content blocks instead of stripping the image data.
    fn supports_vision(&self) -> bool {
        false
    }

    /// Configured tool mode for this provider, if any.
    ///
    /// Returns `None` when the provider has no explicit tool mode override
    /// (the caller should fall back to `Auto` behavior based on `supports_tools()`).
    fn tool_mode(&self) -> Option<ToolMode> {
        None
    }

    /// Stream a completion, yielding delta/done/error events.
    fn stream(&self, messages: Vec<ChatMessage>) -> EventStream<'_>;

    /// Stream a completion with tool support.
    ///
    /// Like `stream()`, but accepts tool schemas and can emit `ToolCallStart`,
    /// `ToolCallArgumentsDelta`, and `ToolCallComplete` events in addition to
    /// text deltas.
    ///
    /// The default delegates only requests without tools.
    /// Providers with native streaming tool support should override this.
    fn stream_with_tools(
        &self,
        messages: Vec<ChatMessage>,
        tools: Vec<serde_json::Value>,
    ) -> EventStream<'_> {
        if !tools.is_empty() {
            return Box::pin(stream::iter([StreamEvent::Error(
                Error::UnsupportedTools {
                    provider: self.name().to_owned(),
                },
            )]));
        }
        self.stream(messages)
    }

    fn stream_with_tools_and_options(
        &self,
        messages: Vec<ChatMessage>,
        tools: Vec<serde_json::Value>,
        options: AgentToolControls,
    ) -> EventStream<'_> {
        if let Err(error) = reject_unsupported_tool_choice(self.name(), &options) {
            return Box::pin(stream::iter([StreamEvent::Error(error)]));
        }
        if matches!(options.tool_choice, Some(ToolChoice::None)) {
            return self.stream_with_tools(messages, Vec::new());
        }
        let mut tools = tools;
        if let Some(active) = &options.active_tools {
            tools.retain(|tool| visible(tool, active));
        }
        self.stream_with_tools(messages, tools)
    }

    /// Stream while reporting the concrete provider/model selected for the attempt.
    fn stream_with_tools_and_options_tracked(
        &self,
        messages: Vec<ChatMessage>,
        tools: Vec<serde_json::Value>,
        options: AgentToolControls,
    ) -> TrackedEventStream<'_> {
        Box::pin(async_stream::stream! {
            let identity = ProviderIdentity::new(self.name(), self.id());
            yield TrackedStreamEvent::Attempt(ProviderAttemptEvent::Started(identity.clone()));
            let mut events = self.stream_with_tools_and_options(messages, tools, options);
            let error = loop {
                let Some(event) = events.next().await else {
                    break Error::UnexpectedEof;
                };
                if let StreamEvent::Error(error) = event {
                    break error;
                }
                let done = matches!(event, StreamEvent::Done(_));
                yield TrackedStreamEvent::Event(event);
                if done {
                    return;
                }
            };
            drop(events);
            yield TrackedStreamEvent::Attempt(ProviderAttemptEvent::Failed {
                identity,
                error: error.clone(),
            });
            yield TrackedStreamEvent::Event(StreamEvent::Error(error));
        })
    }

    /// Configured reasoning effort for this provider instance, if any.
    ///
    /// Providers that support extended thinking (Anthropic, OpenAI o-series)
    /// use this value when building API requests.
    fn reasoning_effort(&self) -> Option<ReasoningEffort> {
        None
    }

    /// Return a new provider with reasoning effort set, if supported.
    ///
    /// Returns `None` for providers that don't support reasoning effort.
    /// Used by sub-agent spawning to apply per-agent reasoning settings
    /// without mutating the shared registry provider.
    fn with_reasoning_effort(
        self: Arc<Self>,
        _effort: ReasoningEffort,
    ) -> Option<Arc<dyn LlmProvider>> {
        None
    }

    /// Send the cheapest request available that proves the model can answer.
    ///
    /// The default implementation streams a tiny prompt and returns as soon as
    /// the first text delta or terminal event arrives. Providers can override
    /// this to use provider-specific low-cost probe requests.
    /// Hosts must enforce [the timeout](Self::probe_timeout) around this future.
    async fn probe(&self) -> Result<()> {
        let mut events = self.stream(vec![ChatMessage::user("ping")]);
        while let Some(event) = events.next().await {
            match event {
                StreamEvent::Delta(text) if !text.is_empty() => return Ok(()),
                StreamEvent::Done(_) => return Ok(()),
                StreamEvent::Error(error) => return Err(error),
                StreamEvent::Delta(_)
                | StreamEvent::ProviderRaw(_)
                | StreamEvent::ReasoningDelta(_)
                | StreamEvent::ToolCallStart { .. }
                | StreamEvent::ToolCallArgumentsDelta { .. }
                | StreamEvent::ToolCallComplete { .. } => continue,
            }
        }
        Err(Error::UnexpectedEof)
    }

    /// Timeout for the completion-based `probe()` fallback.
    ///
    /// Providers with slow model loading (e.g. local LLM servers) should
    /// override this with a longer duration. The default is 30 seconds.
    fn probe_timeout(&self) -> Duration {
        Duration::from_secs(30)
    }

    /// Check whether the provider is reachable and knows about this model.
    ///
    /// The default calls [`probe()`](Self::probe) and may incur charges.
    /// Providers should override this with a catalog/listing check whenever
    /// the server supports one.
    async fn check_availability(&self) -> Result<()> {
        self.probe().await
    }

    /// Fetch runtime model metadata from the provider API.
    ///
    /// The default implementation returns a `ModelMetadata` derived from the
    /// static `context_window()` value. Providers that support a `/models`
    /// endpoint can override this to fetch the actual context length at runtime.
    async fn model_metadata(&self) -> Result<ModelMetadata> {
        Ok(ModelMetadata {
            id: self.id().to_string(),
            context_length: self.context_window(),
        })
    }
}

fn reject_unsupported_tool_choice(provider_name: &str, options: &AgentToolControls) -> Result<()> {
    options.validate()?;
    if matches!(
        options.tool_choice,
        Some(ToolChoice::Tool { .. } | ToolChoice::Any)
    ) {
        return Err(Error::UnsupportedToolChoice {
            provider: provider_name.to_owned(),
        });
    }
    Ok(())
}

fn visible(tool: &serde_json::Value, active: &[String]) -> bool {
    let Some(name) = tool
        .get("function")
        .unwrap_or(tool)
        .get("name")
        .and_then(serde_json::Value::as_str)
    else {
        return false;
    };
    active.iter().any(|allowed| allowed == name)
}
