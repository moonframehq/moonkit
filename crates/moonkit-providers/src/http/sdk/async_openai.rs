//! Adapted from Moltis providers/src/async_openai_provider.rs.
use {
    super::validate,
    crate::{
        Endpoint,
        http::transport,
        openai_compat::{UsageSnapshot, parse_openai_compat_usage_from_payload},
    },
    ::async_openai::types::chat::{
        ChatCompletionRequestMessage, ChatCompletionStreamOptions, CreateChatCompletionRequest,
        CreateChatCompletionRequestArgs, CreateChatCompletionResponse,
        CreateChatCompletionStreamResponse, FinishReason,
    },
    async_trait::async_trait,
    moonkit_llm::{
        ChatMessage, CompletionResponse, Error, EventStream, LlmProvider, Result, StreamEvent,
    },
    reqwest::Method,
    serde_json::Value,
};

/// Chat Completions with async-openai request, response and usage types.
/// Both transports require a key, use direct connections and disable redirects.
#[derive(Clone)]
pub struct AsyncOpenAiProvider {
    endpoint: Endpoint,
    model: String,
}

impl AsyncOpenAiProvider {
    /// Bind an instance alias and raw model ID to an approved, versioned API root.
    pub fn new(provider: &str, base_url: &str, api_key: &str, model: &str) -> crate::Result<Self> {
        let endpoint = Endpoint::new(provider, base_url, Some(api_key))?;
        if endpoint.key.is_none() {
            return Err(crate::Error::InvalidCredential);
        }
        Ok(Self {
            endpoint,
            model: model.into(),
        })
    }

    fn request(
        &self,
        messages: &[ChatMessage],
        tools: &[Value],
    ) -> Result<CreateChatCompletionRequest> {
        validate(self.name(), messages, tools)?;
        let messages = messages
            .iter()
            .map(|message| {
                serde_json::from_value::<ChatCompletionRequestMessage>(message.to_openai_value())
                    .map_err(|_| Error::InvalidRequest("unsupported OpenAI message".into()))
            })
            .collect::<Result<Vec<_>>>()?;
        CreateChatCompletionRequestArgs::default()
            .model(self.id())
            .messages(messages)
            .build()
            .map_err(|_| Error::InvalidRequest("invalid Chat Completions request".into()))
    }

    fn decode(&self, data: &str, tokens: &mut UsageSnapshot) -> Result<Vec<StreamEvent>> {
        let invalid = || Error::Protocol("invalid OpenAI event".into());
        let body: Value = serde_json::from_str(data).map_err(|_| invalid())?;
        if !body["error"].is_null() {
            return Err(transport::remote_error(&body).unwrap_or_else(invalid));
        }
        // Compatible APIs may add reasoning fields absent from
        // async-openai's ChatCompletionStreamResponseDelta.
        let reasoning = reasoning(&body["choices"][0]["delta"]);
        tokens.update(&body);
        let event: CreateChatCompletionStreamResponse =
            serde_json::from_value(body).map_err(|_| invalid())?;
        let Some(choice) = event.choices.into_iter().next() else {
            return Ok(vec![]);
        };
        Self::check_finish(
            choice.finish_reason,
            choice
                .delta
                .tool_calls
                .is_some_and(|calls| !calls.is_empty()),
        )?;
        let mut events = Vec::new();
        if let Some(text) = reasoning {
            events.push(StreamEvent::ReasoningDelta(text));
        }
        if let Some(text) = choice.delta.content
            && !text.is_empty()
        {
            events.push(StreamEvent::Delta(text));
        }
        Ok(events)
    }

    fn check_finish(reason: Option<FinishReason>, calls: bool) -> Result<()> {
        if calls
            || matches!(
                reason,
                Some(FinishReason::FunctionCall | FinishReason::ToolCalls)
            )
        {
            return Err(Error::DeliveryUnknown);
        }
        if matches!(
            reason,
            Some(FinishReason::Length | FinishReason::ContentFilter)
        ) {
            return Err(Error::Protocol("incomplete OpenAI response".into()));
        }
        Ok(())
    }
}

fn reasoning(message: &Value) -> Option<String> {
    ["reasoning_content", "reasoning"]
        .into_iter()
        .find_map(|key| message[key].as_str().filter(|s| !s.is_empty()))
        .map(str::to_owned)
}

#[async_trait]
impl LlmProvider for AsyncOpenAiProvider {
    fn name(&self) -> &str {
        &self.endpoint.provider
    }

    fn id(&self) -> &str {
        &self.model
    }

    fn history_scope(&self) -> Option<String> {
        Some(self.endpoint.scope(self.id(), "async-openai"))
    }

    fn context_window(&self) -> u32 {
        crate::context_window_for_model(self.id())
    }

    fn tool_mode(&self) -> Option<moonkit_llm::ToolMode> {
        // The adapter cannot encode the history following a text tool call.
        Some(moonkit_llm::ToolMode::Off)
    }

    fn supports_vision(&self) -> bool {
        crate::ModelCapabilities::infer(self.id()).vision
    }

    async fn complete(
        &self,
        messages: &[ChatMessage],
        tools: &[Value],
    ) -> Result<CompletionResponse> {
        let request = self.request(messages, tools)?;
        // The SDK's create() erases HTTP status and has its own retry loop.
        // Keep its typed request and response but distinguish an actual 429
        // from a gateway error whose JSON body claims a rate limit.
        let req = self
            .endpoint
            .request(Method::POST, "chat/completions")?
            .json(&request);
        let response = transport::inference(req).await?;
        let body = transport::json(response)
            .await
            .map_err(transport::after_acceptance)?;
        let usage = parse_openai_compat_usage_from_payload(&body).unwrap_or_default();
        let reasoning = reasoning(&body["choices"][0]["message"]);
        let response: CreateChatCompletionResponse = serde_json::from_value(body)
            .map_err(|_| Error::Protocol("invalid Chat Completions response".into()))?;
        let choice = response
            .choices
            .into_iter()
            .next()
            .ok_or(Error::DeliveryUnknown)?;
        Self::check_finish(
            choice.finish_reason,
            choice
                .message
                .tool_calls
                .is_some_and(|calls| !calls.is_empty()),
        )?;
        let text = choice
            .message
            .content
            .filter(|text| !text.is_empty())
            .ok_or(Error::DeliveryUnknown)?;
        Ok(CompletionResponse {
            text: Some(text),
            reasoning,
            usage,
            ..Default::default()
        })
    }

    fn stream(&self, messages: Vec<ChatMessage>) -> EventStream<'_> {
        // SDK 0.32's create_stream spawns an unbounded reconnecting reader
        // and hides [DONE]. Retain its wire types but drive SSE by polling
        // the response directly so cancellation and premature EOF are visible.
        super::chat_stream(
            move || {
                let mut request = self.request(&messages, &[])?;
                request.stream = Some(true);
                request.stream_options = Some(ChatCompletionStreamOptions {
                    include_usage: Some(true),
                    include_obfuscation: None,
                });
                Ok(self
                    .endpoint
                    .request(Method::POST, "chat/completions")?
                    .json(&request))
            },
            |data, tokens| self.decode(data, tokens),
            UsageSnapshot::finish,
        )
    }
}
