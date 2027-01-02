mod input;

use {
    super::{Protocol, Provider, anthropic, sse, transport},
    crate::openai_compat as compat,
    async_trait::async_trait,
    futures_util::StreamExt,
    moonkit_llm::{
        AgentToolControls, CacheRetention, ChatMessage, CompletionResponse, Error, EventStream,
        LlmProvider, ModelMetadata, ReasoningEffort, Result, StreamEvent, ToolChoice, ToolMode,
    },
    reqwest::Method,
    serde_json::{Value, json},
    std::sync::Arc,
};

#[derive(Clone, Copy)]
enum Operation {
    Complete,
    Stream,
    Probe,
}

// Retain the original messages only for a possible Copilot wire switch.
// Re-encoding the serialized chat body would lose images and tool metadata.
struct CopilotInput {
    messages: Vec<ChatMessage>,
    tools: Vec<Value>,
    options: AgentToolControls,
    operation: Operation,
}

struct Inference {
    shared_tools: Option<Arc<Vec<Value>>>,
    history: Vec<ChatMessage>,
    copilot: Option<Box<CopilotInput>>,
    protocol: Protocol,
    path: &'static str,
    body: Value,
}

impl Inference {
    fn request(&self, provider: &Provider) -> Result<reqwest::RequestBuilder> {
        let accept = if self.body["stream"] == true {
            "text/event-stream"
        } else {
            "application/json"
        };
        Ok(provider
            .endpoint
            .request(Method::POST, self.path)?
            .header("accept", accept)
            .json(&input::Body {
                fields: &self.body,
                tools: self.shared_tools.as_deref().map(Vec::as_slice),
                history: &self.history,
            }))
    }

    async fn send(self, provider: &Provider) -> Result<(Protocol, reqwest::Response)> {
        if let super::backend::Backend::Mistral(pacing) = &provider.endpoint.backend
            && self.protocol == Protocol::ChatCompletions
        {
            return Ok((self.protocol, pacing.send(|| self.request(provider)).await?));
        }
        let request = self.request(provider)?;
        // reqwest has encoded the body. Release the source data before
        // waiting for the first byte of a potentially long response.
        drop(self.history);
        drop(self.shared_tools);
        drop(self.body);
        let Some(input) = self.copilot else {
            return Ok((self.protocol, transport::inference(request).await?));
        };
        if let Some(response) = super::copilot::send_chat(request).await? {
            return Ok((self.protocol, response));
        }
        let mut alternate = provider.clone();
        alternate.endpoint.protocol = Protocol::Responses;
        let next =
            alternate.inference(input.messages, input.tools, &input.options, input.operation)?;
        let response = transport::inference(next.request(&alternate)?).await?;
        Ok((next.protocol, response))
    }
}

impl Provider {
    fn protocol(&self, has_tools: bool) -> Protocol {
        if self.endpoint.protocol != Protocol::ChatCompletions {
            return self.endpoint.protocol;
        }
        if self.model_capabilities.requires_responses_api
            || (self.capabilities.responses_required_for_reasoning_tools
                && has_tools
                && (self.reasoning_effort.is_some()
                    || crate::model_capabilities::is_gpt6_or_newer(&self.model)))
        {
            return Protocol::Responses;
        }
        Protocol::ChatCompletions
    }

    fn inference(
        &self,
        messages: Vec<ChatMessage>,
        mut tools: Vec<Value>,
        options: &AgentToolControls,
        operation: Operation,
    ) -> Result<Inference> {
        let stream = matches!(operation, Operation::Stream);
        options.validate()?;
        self.check_history(&messages)?;
        if let Some(active) = &options.active_tools {
            tools.retain(|tool| active.iter().any(|name| tool["name"] == *name));
        }
        if matches!(options.tool_choice, Some(ToolChoice::None)) {
            tools.clear()
        }
        let mut names = std::collections::HashSet::new();
        for tool in &tools {
            let name = tool["name"].as_str().unwrap_or_default();
            if name.trim().is_empty() || !tool["parameters"].is_object() {
                return Err(Error::InvalidRequest("invalid tool definition".into()));
            }
            if !names.insert(name) {
                return Err(Error::InvalidRequest("duplicate tool name".into()));
            }
        }
        if let Some(ToolChoice::Tool { name }) = &options.tool_choice
            && !tools.iter().any(|t| t["name"] == *name)
        {
            return Err(Error::InactiveTool { name: name.clone() });
        }
        if tools.is_empty() && matches!(options.tool_choice, Some(ToolChoice::Any)) {
            return Err(Error::InvalidRequest(
                "forced tool choice requires tools".into(),
            ));
        }
        if !tools.is_empty() && !self.supports_tools() {
            return Err(Error::UnsupportedTools {
                provider: self.name().into(),
            });
        }
        let protocol = self.protocol(!tools.is_empty());
        let mut copilot_messages = None;
        let mut history = Vec::new();
        let mut shared_tools = None;
        let (path, mut body) = match protocol {
            Protocol::ChatCompletions => {
                let mut chat = self.serialize_messages_for_request(&messages);
                self.apply_openrouter_cache_control(&mut chat);
                let mut body = json!({"model":self.model});
                body["messages"] = Value::Array(chat);
                if stream {
                    body["stream_options"] = json!({"include_usage":true});
                }
                self.apply_system_prompt_rewrite(&mut body);
                if !tools.is_empty() {
                    body["tools"] = Value::Array(self.prepare_chat_tools(&tools));
                }
                self.apply_reasoning_effort_chat(&mut body);
                if matches!(self.endpoint.backend, super::backend::Backend::Copilot(_)) {
                    copilot_messages = Some(messages);
                }
                ("chat/completions", body)
            },
            Protocol::Responses => {
                // The WebSocket path edits and replays the complete JSON tree.
                let messages = match self.channel {
                    super::Channel::Sse => {
                        let (instructions, input) = input::separate_instructions(messages);
                        history = input;
                        instructions
                    },
                    #[cfg(feature = "websocket")]
                    super::Channel::Socket(_) => messages,
                };
                let request = self.prepare_responses_sse_body(messages, &tools, options);
                shared_tools = request.tools;
                ("responses", request.fields)
            },
            Protocol::Anthropic => {
                if self.reasoning_effort.is_some()
                    && matches!(
                        options.tool_choice,
                        Some(ToolChoice::Any | ToolChoice::Tool { .. })
                    )
                {
                    return Err(Error::UnsupportedToolChoice {
                        provider: self.name().into(),
                    });
                }
                let caching = !matches!(self.cache_retention, CacheRetention::None);
                let (system, chat) = anthropic::to_anthropic_messages(&messages, caching);
                let mut body = json!({"model":self.model,"max_tokens":4096});
                body["messages"] = Value::Array(chat);
                if let Some(system) = system {
                    body["system"] = system;
                }
                if !tools.is_empty() {
                    body["tools"] = Value::Array(anthropic::to_anthropic_tools(&tools));
                }
                self.apply_thinking(&mut body);
                ("messages", body)
            },
        };
        if !tools.is_empty() {
            let choice = match (&options.tool_choice, protocol) {
                (Some(ToolChoice::Any), Protocol::Anthropic) => Some(json!({"type":"any"})),
                (Some(ToolChoice::Any), _) => Some(json!("required")),
                (Some(ToolChoice::Tool { name }), Protocol::Anthropic) => {
                    Some(json!({"type":"tool","name":name}))
                },
                (Some(ToolChoice::Tool { name }), Protocol::Responses) => {
                    Some(json!({"type":"function","name":name}))
                },
                (Some(ToolChoice::Tool { name }), Protocol::ChatCompletions) => {
                    Some(json!({"type":"function","function":{"name":name}}))
                },
                (Some(ToolChoice::Auto), Protocol::Anthropic) => Some(json!({"type":"auto"})),
                (None | Some(ToolChoice::Auto), Protocol::Responses) => Some(json!("auto")),
                (None | Some(ToolChoice::Auto | ToolChoice::None), _) => None,
            };
            if let Some(choice) = choice {
                body["tool_choice"] = choice;
            }
        }
        body["stream"] = json!(stream);
        if matches!(operation, Operation::Probe) {
            match protocol {
                Protocol::ChatCompletions
                    if self.model_capabilities.reasoning
                        && !matches!(self.endpoint.backend, super::backend::Backend::NearAi) =>
                {
                    body["max_completion_tokens"] = json!(16)
                },
                Protocol::Responses => body["max_output_tokens"] = json!(16),
                Protocol::ChatCompletions | Protocol::Anthropic => body["max_tokens"] = json!(1),
            }
        }
        Ok(Inference {
            shared_tools,
            history,
            copilot: copilot_messages.map(|messages| {
                Box::new(CopilotInput {
                    messages,
                    tools,
                    options: options.clone(),
                    operation,
                })
            }),
            protocol,
            path,
            body,
        })
    }

    async fn start_stream(
        &self,
        messages: Vec<ChatMessage>,
        tools: Vec<Value>,
        options: &AgentToolControls,
    ) -> Result<futures_util::stream::BoxStream<'static, Result<StreamEvent>>> {
        let request = self.inference(messages, tools, options, Operation::Stream)?;
        let request = match &self.channel {
            super::Channel::Sse => request,
            #[cfg(feature = "websocket")]
            super::Channel::Socket(pool) => {
                let mut request = request;
                if let Some(stream) = pool
                    .start(&self.endpoint, request.protocol, &mut request.body)
                    .await?
                {
                    return Ok(stream);
                }
                request
            },
        };
        let (protocol, response) = request.send(self).await?;
        Ok(sse::events(protocol, response))
    }
}

#[async_trait]
impl LlmProvider for Provider {
    fn name(&self) -> &str {
        &self.endpoint.provider
    }

    fn id(&self) -> &str {
        &self.model
    }

    fn history_scope(&self) -> Option<String> {
        Some(self.scope.clone())
    }

    fn context_window(&self) -> u32 {
        self.model_capabilities.context_window
    }

    fn supports_vision(&self) -> bool {
        self.model_capabilities.vision
    }

    fn tool_mode(&self) -> Option<ToolMode> {
        self.tool_mode_override
    }

    fn supports_tools(&self) -> bool {
        match self.tool_mode_override {
            Some(ToolMode::Native) => true,
            Some(ToolMode::Off | ToolMode::Text) => false,
            Some(ToolMode::Auto) | None => self.model_capabilities.tools,
        }
    }

    fn reasoning_effort(&self) -> Option<ReasoningEffort> {
        self.reasoning_effort
    }

    fn with_reasoning_effort(
        self: Arc<Self>,
        effort: ReasoningEffort,
    ) -> Option<Arc<dyn LlmProvider>> {
        let provider = self.as_ref().clone().with_effort(effort);
        provider.reasoning_effort_str()?;
        Some(Arc::new(provider))
    }

    fn probe_timeout(&self) -> std::time::Duration {
        self.probe_timeout
    }

    async fn probe(&self) -> Result<()> {
        let messages = vec![ChatMessage::user("ping")];
        let mut cheap = self.clone();
        cheap.reasoning_effort = None;
        if self.endpoint.backend.stream_only() {
            let mut stream = cheap.stream(messages);
            while let Some(event) = stream.next().await {
                if let StreamEvent::Error(error) = event {
                    return Err(error);
                }
                if matches!(event, StreamEvent::Delta(_) | StreamEvent::Done(_)) {
                    return Ok(());
                }
            }
            return Err(Error::UnexpectedEof);
        }
        let request = cheap.inference(
            messages,
            vec![],
            &AgentToolControls::default(),
            Operation::Probe,
        )?;
        let (protocol, response) = request.send(&cheap).await?;
        let body = transport::json(response)
            .await
            .map_err(transport::after_acceptance)?;
        check_probe(protocol, &body)
    }

    async fn check_availability(&self) -> Result<()> {
        self.model_metadata().await.map(|_| ())
    }

    async fn model_metadata(&self) -> Result<ModelMetadata> {
        let capabilities = self.discover_capabilities().await.map_err(|e| match e {
            crate::Error::Request(failure) => failure,
            crate::Error::NoModels => Error::ModelNotFound,
            crate::Error::InvalidEndpoint | crate::Error::InvalidCredential => {
                Error::InvalidRequest("invalid endpoint".into())
            },
        })?;
        Ok(ModelMetadata {
            id: self.model.clone(),
            context_length: capabilities.context_window,
        })
    }

    async fn complete(
        &self,
        messages: &[ChatMessage],
        tools: &[Value],
    ) -> Result<CompletionResponse> {
        self.complete_with_options(messages, tools, &AgentToolControls::default())
            .await
    }

    async fn complete_with_options(
        &self,
        messages: &[ChatMessage],
        tools: &[Value],
        options: &AgentToolControls,
    ) -> Result<CompletionResponse> {
        if self.endpoint.backend.stream_only() {
            let stream = self.stream_with_tools_and_options(
                messages.to_vec(),
                tools.to_vec(),
                options.clone(),
            );
            return super::collect::completion(stream, tools).await;
        }
        let request = self.inference(
            messages.to_vec(),
            tools.to_vec(),
            options,
            Operation::Complete,
        )?;
        let (protocol, response) = request.send(self).await?;
        let body = transport::json(response)
            .await
            .map_err(transport::after_acceptance)?;
        let mut result = completion(protocol, &body).map_err(transport::after_acceptance)?;
        super::replay::capture(protocol, &body, &mut result.tool_calls)?;
        for call in &mut result.tool_calls {
            self.bind_call(&mut call.metadata);
        }
        moonkit_llm::normalize_tool_call_arguments_from_schemas(&mut result.tool_calls, tools);
        Ok(result)
    }

    fn stream(&self, messages: Vec<ChatMessage>) -> EventStream<'_> {
        self.stream_with_tools(messages, vec![])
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
        let stream = async_stream::try_stream! {
            let mut events = self.start_stream(messages, tools, &options).await?;
            while let Some(event) = events.next().await {
                let mut event = event.map_err(transport::after_acceptance)?;
                if let StreamEvent::ToolCallStart {metadata,..} = &mut event {
                    self.bind_call(metadata);
                }
                yield event;
            }
        };
        transport::events(stream)
    }
}

// A tiny probe can legitimately run out of output tokens. An explicit
// rejection, cancellation or other interruption must not certify a model.
fn check_probe(protocol: Protocol, body: &Value) -> Result<()> {
    let valid = match protocol {
        Protocol::ChatCompletions => {
            let choice = &body["choices"][0];
            choice["message"].is_object()
                && (choice["finish_reason"].is_null()
                    || matches!(choice["finish_reason"].as_str(), Some("stop" | "length")))
        },
        Protocol::Responses => {
            let capped = body["status"] == "incomplete"
                && body["incomplete_details"]["reason"] == "max_output_tokens";
            if !capped {
                check_responses_status(body)?;
            }
            body["output"].is_array()
        },
        Protocol::Anthropic => {
            if body["stop_reason"] != "max_tokens" {
                anthropic::check_stop(body)?;
            }
            body["content"].is_array()
        },
    };
    if valid {
        return Ok(());
    }
    Err(Error::EmptyStream)
}

fn check_responses_status(body: &Value) -> Result<()> {
    if !body["incomplete_details"].is_null()
        || (!body["status"].is_null() && body["status"] != "completed")
        || body["output"].as_array().is_some_and(|items| {
            items
                .iter()
                .any(|item| !item["status"].is_null() && item["status"] != "completed")
        })
    {
        return Err(transport::interrupted(body)
            .map(transport::after_acceptance)
            .unwrap_or_else(|| Error::Protocol("incomplete response".into())));
    }
    Ok(())
}

fn completion(protocol: Protocol, body: &Value) -> Result<CompletionResponse> {
    let usage = compat::parse_openai_compat_usage_from_payload(body).unwrap_or_default();
    let interrupted = || Error::Protocol("incomplete response".into());
    let response = match protocol {
        Protocol::ChatCompletions => {
            let choice = &body["choices"][0];
            if !choice["finish_reason"].is_null()
                && !matches!(
                    choice["finish_reason"].as_str(),
                    Some("stop" | "tool_calls" | "function_call")
                )
            {
                return Err(interrupted());
            }
            let msg = &choice["message"];
            let tool_calls = compat::parse_tool_calls(msg);
            if (!msg["tool_calls"].is_null()
                && msg["tool_calls"]
                    .as_array()
                    .is_none_or(|calls| calls.len() != tool_calls.len()))
                || !msg["function_call"].is_null()
                || (matches!(
                    choice["finish_reason"].as_str(),
                    Some("tool_calls" | "function_call")
                ) && tool_calls.is_empty())
            {
                return Err(interrupted());
            }
            let (visible, thinking) =
                compat::strip_think_tags(msg["content"].as_str().unwrap_or_default());
            let reasoning = msg["reasoning_content"]
                .as_str()
                .or_else(|| msg["reasoning"].as_str())
                .unwrap_or(&thinking);
            CompletionResponse {
                text: (!visible.is_empty()).then_some(visible),
                reasoning: (!reasoning.is_empty()).then(|| reasoning.to_owned()),
                tool_calls,
                usage,
            }
        },
        Protocol::Responses => {
            check_responses_status(body)?;
            compat::parse_responses_completion(body)
        },
        Protocol::Anthropic => {
            anthropic::check_stop(body)?;
            let blocks = body["content"].as_array().ok_or_else(interrupted)?;
            if blocks
                .iter()
                .any(|block| block["type"] == "tool_use" && !block["input"].is_object())
                || (body["stop_reason"] == "tool_use"
                    && !blocks.iter().any(|block| block["type"] == "tool_use"))
            {
                return Err(interrupted());
            }
            let collect = |key: &str| {
                let text = blocks
                    .iter()
                    .filter(|b| b["type"] == key)
                    .filter_map(|b| b[key].as_str())
                    .collect::<String>();
                (!text.is_empty()).then_some(text)
            };
            CompletionResponse {
                text: collect("text"),
                reasoning: collect("thinking"),
                tool_calls: anthropic::parse_tool_calls(blocks),
                usage,
            }
        },
    };
    // Keep argument diagnostics for the runner's validation feedback. A
    // missing or ambiguous call identity cannot safely receive a tool result.
    let mut ids = std::collections::HashSet::new();
    if response.tool_calls.iter().any(|call| {
        call.id.trim().is_empty() || call.name.trim().is_empty() || !ids.insert(&call.id)
    }) {
        return Err(interrupted());
    }
    if response.text.is_none() && response.tool_calls.is_empty() {
        return Err(Error::EmptyStream);
    }
    Ok(response)
}
