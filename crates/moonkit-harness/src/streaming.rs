//! One tracked model call. A provider Done finishes this call only. Assemble
//! sparse tool indices by first appearance, never by allocating up to max(index).

pub(super) mod budget;
mod output;

use std::{collections::HashMap, future::poll_fn, sync::Mutex, task::Poll};

use {
    moonkit_llm::{
        AgentToolControls, ChatMessage, CompletionResponse, Error, LlmProvider,
        ProviderAttemptEvent, ProviderIdentity, Result, StreamEvent, ToolCall, TrackedEventStream,
        TrackedStreamEvent, Usage, decode_tool_call_arguments_from_str,
    },
    serde_json::Value,
};

use {
    crate::{
        Delivery, Host, RunnerEvent,
        deltas::{Channel, Deltas},
        error::ambiguous,
        runner::Stop,
    },
    budget::Budget,
    output::Output,
};

pub(super) const MAX_TOOL_CALLS: usize = 1024;

struct PendingCall {
    call: ToolCall,
    arguments: String,
    complete: bool,
}

#[derive(Default)]
struct Calls {
    indices: HashMap<usize, usize>,
    calls: Vec<PendingCall>,
}

impl Calls {
    fn get(&mut self, index: usize) -> Result<&mut PendingCall> {
        self.indices
            .get(&index)
            .and_then(|pos| self.calls.get_mut(*pos))
            .filter(|c| !c.complete)
            .ok_or_else(|| Error::Protocol("unknown or closed tool call".into()))
    }

    fn finish(self) -> Result<Vec<ToolCall>> {
        self.calls
            .into_iter()
            .map(|mut pending| {
                if !pending.complete {
                    return Err(Error::UnexpectedEof);
                }
                let decoded = decode_tool_call_arguments_from_str(&pending.arguments);
                // A closing brace invented by JSON repair can turn a cut-off
                // number into a valid but different action. Only repair syntax
                // inside an otherwise complete object.
                if decoded.diagnostic.is_some()
                    && !pending.arguments.trim().is_empty()
                    && serde_json::from_str::<Value>(&pending.arguments).is_err_and(|e| e.is_eof())
                {
                    return Err(Error::UnexpectedEof);
                }
                pending.call.arguments = decoded.arguments;
                pending.call.argument_diagnostic = decoded.diagnostic;
                Ok(pending.call)
            })
            .collect()
    }
}

#[derive(PartialEq, Eq)]
enum Tracking {
    Unreported,
    Started,
    Failed,
}

pub(super) struct Attempt<'a> {
    host: &'a dyn Host,
    provider: &'a dyn LlmProvider,
    pub identity: ProviderIdentity,
    pub progress: bool,
    tracking: Tracking,
    pub first_delta: Option<std::time::Instant>,
    pub raw_events: usize,
}

impl<'a> Attempt<'a> {
    pub fn new(
        host: &'a dyn Host,
        provider: &'a dyn LlmProvider,
        identity: ProviderIdentity,
    ) -> Self {
        Self {
            host,
            provider,
            identity,
            progress: false,
            tracking: Tracking::Unreported,
            first_delta: None,
            raw_events: 0,
        }
    }

    pub fn reported_failure(&self) -> bool {
        self.tracking == Tracking::Failed
    }

    fn track(&mut self, event: ProviderAttemptEvent) -> Result<()> {
        let mut result = Ok(());
        match &event {
            ProviderAttemptEvent::Started(identity) => {
                if self.progress || self.tracking == Tracking::Started {
                    return Err(Error::DeliveryUnknown);
                }
                self.tracking = Tracking::Started;
                self.identity = identity.clone();
            },
            ProviderAttemptEvent::Failed { error, .. } => {
                self.tracking = Tracking::Failed;
                // Stop pulling a wrapper's stream before it can start an
                // internal fallback, even if no user-visible token arrived.
                if self.progress || ambiguous(error) || matches!(error, Error::Cancelled) {
                    result = Err(error.clone());
                }
            },
        }
        self.host.event(RunnerEvent::Attempt(event));
        result
    }

    /// A tracked completion can report a failed transport and then yield
    /// before selecting another endpoint. Stop at that poll boundary and
    /// retain the original error even if the wrapper masks it on return.
    pub async fn complete(
        &mut self,
        messages: &[ChatMessage],
        tools: &[Value],
        controls: &AgentToolControls,
    ) -> Result<CompletionResponse> {
        let provider = self.provider;
        let terminal = Mutex::new(None);
        let mut track = |event| {
            if let Err(error) = self.track(event) {
                terminal
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .get_or_insert(error);
            }
        };
        let mut future =
            provider.complete_with_options_tracked(messages, tools, controls, &mut track);
        poll_fn(|cx| {
            let result = future.as_mut().poll(cx);
            if let Some(error) = terminal
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .take()
            {
                return Poll::Ready(Err(error));
            }
            result
        })
        .await
    }

    fn usage(&self, usage: &Usage) {
        self.host.event(RunnerEvent::Usage {
            provider: self.identity.clone(),
            usage: usage.clone(),
        });
    }

    pub async fn request(
        &mut self,
        delivery: Delivery,
        messages: Vec<ChatMessage>,
        tools: Vec<Value>,
        controls: AgentToolControls,
        stop: &Stop<'_>,
    ) -> Result<CompletionResponse> {
        let provider = self.provider;
        if delivery == Delivery::Complete {
            let mut response = self.complete(&messages, &tools, &controls).await?;
            self.usage(&response.usage);
            let mut deltas = Deltas::<false>::default();
            deltas.thought(response.reasoning.as_deref().unwrap_or_default());
            deltas.push(response.text.as_deref().unwrap_or_default());
            deltas.finish();
            response.text = nonempty(deltas.text);
            response.reasoning = nonempty(deltas.reasoning);
            return Ok(response);
        }

        let mut stream = provider.stream_with_tools_and_options_tracked(messages, tools, controls);
        let mut output = Output::new(self.host, stop);
        let result = self.receive(&mut stream, &mut output).await;
        drop(stream);
        if crate::runner::check_stop(stop).is_err() {
            return Err(Error::Cancelled);
        }
        output.finish().await?;
        let (usage, calls) = result?;
        self.usage(&usage);
        let deltas = output.into_deltas();
        Ok(CompletionResponse {
            text: nonempty(deltas.text),
            reasoning: nonempty(deltas.reasoning),
            tool_calls: calls.finish()?,
            usage,
        })
    }

    async fn receive(
        &mut self,
        stream: &mut TrackedEventStream<'_>,
        output: &mut Output<'_, '_>,
    ) -> Result<(Usage, Calls)> {
        let mut calls = Calls::default();
        let mut budget = Budget::new();
        while let Some(event) = output.next(stream).await? {
            let event = match event {
                TrackedStreamEvent::Attempt(event) => {
                    // Tracked providers can report failure before yielding
                    // the corresponding stream error (or without yielding it).
                    if self.progress {
                        output.finish().await?;
                    }
                    self.track(event)?;
                    continue;
                },
                TrackedStreamEvent::Event(event) => event,
            };
            // Even an empty delta, a raw frame or a buffered tool can
            // precede a billable response without producing visible text.
            if !matches!(event, StreamEvent::Error(_)) {
                self.progress = true;
            }
            budget.accept(&event)?;
            match event {
                StreamEvent::Delta(delta) => {
                    if !delta.is_empty() {
                        self.first_delta.get_or_insert_with(|| self.host.now());
                    }
                    output.push(Channel::Text, &delta).await?;
                },
                StreamEvent::ReasoningDelta(delta) => {
                    if !delta.is_empty() {
                        self.first_delta.get_or_insert_with(|| self.host.now());
                    }
                    output.push(Channel::Reasoning, &delta).await?;
                },
                StreamEvent::ProviderRaw(_) => {
                    self.raw_events = self.raw_events.saturating_add(1);
                },
                StreamEvent::ToolCallStart {
                    id,
                    name,
                    index,
                    metadata,
                } => {
                    output.drain().await?;
                    if calls.indices.insert(index, calls.calls.len()).is_some() {
                        return Err(Error::Protocol("duplicate tool index".into()));
                    }
                    calls.calls.push(PendingCall {
                        call: ToolCall {
                            id,
                            name,
                            metadata,
                            arguments: Value::Null,
                            argument_diagnostic: None,
                        },
                        arguments: String::new(),
                        complete: false,
                    });
                },
                StreamEvent::ToolCallArgumentsDelta { index, delta } => {
                    calls.get(index)?.arguments.push_str(&delta);
                },
                StreamEvent::ToolCallComplete { index } => calls.get(index)?.complete = true,
                StreamEvent::Error(error) => return Err(error),
                StreamEvent::Done(usage) => return Ok((usage, calls)),
            }
        }
        Err(Error::UnexpectedEof)
    }
}

fn nonempty(text: String) -> Option<String> {
    (!text.is_empty()).then_some(text)
}
