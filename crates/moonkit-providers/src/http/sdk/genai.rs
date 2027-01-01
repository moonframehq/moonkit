//! Adapted from Moltis providers/src/genai_provider.rs.
mod anthropic;
mod chat;

pub use ::genai::adapter::AdapterKind as GenaiAdapter;
use {
    super::{private, validate},
    crate::{Endpoint, http::transport},
    ::genai::{
        Client, ModelIden, ServiceTarget,
        chat::{
            ChatMessage as Message, ChatOptions, ChatRequest, ChatStreamEvent, ContentPart as Part,
        },
        resolver::{AuthData, Endpoint as Target},
    },
    async_trait::async_trait,
    futures_util::StreamExt,
    moonkit_llm::{
        ChatMessage, CompletionResponse, ContentPart, Error, EventStream, InputTokenAccounting,
        LlmProvider, Result, StreamEvent, Usage, UserContent,
    },
    secrecy08::ExposeSecret,
    serde_json::Value,
};

/// A GenAI client bound to one model, one API root and one credential.
#[derive(Clone)]
pub struct GenaiProvider {
    model: String,
    endpoint: Endpoint,
    adapter: GenaiAdapter,
    scope: String,
    accounting: InputTokenAccounting,
    client: Client,
}

impl GenaiProvider {
    /// Select an SDK wire adapter explicitly. Pass a plain API-key endpoint
    /// with the adapter's versioned root. OAuth presets use the native path.
    pub fn new(
        endpoint: &Endpoint,
        model: &str,
        adapter: GenaiAdapter,
        accounting: InputTokenAccounting,
    ) -> Result<Self> {
        if !matches!(endpoint.backend, crate::http::backend::Backend::Compatible) {
            return Err(Error::InvalidRequest(
                "GenAI requires a plain API-key endpoint".into(),
            ));
        }
        let key = endpoint.key.clone().ok_or(Error::Authentication)?;
        // GenAI 0.5's Zai implementation replaces the resolved endpoint.
        // Its OpenAI-compatible route can be used with an explicit root.
        if adapter == GenaiAdapter::Zai {
            return Err(Error::InvalidRequest(
                "GenAI Zai overrides the configured endpoint".into(),
            ));
        }
        // Gemini interpolates the model name into the URL. Disallow
        // namespaces, path traversal and query/fragment injection.
        if model.is_empty()
            || model.contains("::")
            || model.split('/').any(|part| matches!(part, "" | "." | ".."))
            || !model
                .bytes()
                .all(|c| c.is_ascii_alphanumeric() || b"-_./:".contains(&c))
        {
            return Err(Error::InvalidRequest("invalid GenAI model ID".into()));
        }
        let id = ModelIden::new(adapter, model.to_owned());
        let target =
            Target::from_owned(format!("{}/", endpoint.base.as_str().trim_end_matches('/')));
        let client = Client::builder()
            .with_reqwest(endpoint.client.clone())
            .with_model_mapper_fn(move |_| Ok(id.clone()))
            .with_auth_resolver_fn(move |_| {
                Ok(Some(AuthData::from_single(key.expose_secret().clone())))
            })
            .with_service_target_resolver_fn(move |mut value: ServiceTarget| {
                value.endpoint = target.clone();
                Ok(value)
            })
            .build();
        Ok(Self {
            model: model.into(),
            endpoint: endpoint.clone(),
            adapter,
            scope: endpoint.scope(model, &format!("genai-{adapter:?}")),
            accounting,
            client,
        })
    }

    fn request(&self, messages: &[ChatMessage], tools: &[Value]) -> Result<ChatRequest> {
        validate(self.name(), messages, tools)?;
        let mut out = Vec::with_capacity(messages.len());
        for message in messages {
            out.push(match message {
                ChatMessage::System { content } => Message::system(content),
                ChatMessage::Assistant { content, .. } => {
                    Message::assistant(content.as_deref().unwrap_or_default())
                },
                ChatMessage::User {
                    content: UserContent::Text(text),
                    ..
                } => Message::user(text),
                ChatMessage::User {
                    content: UserContent::Multimodal(parts),
                    ..
                } => {
                    let parts = parts
                        .iter()
                        .map(|part| match part {
                            ContentPart::Text(text) => Part::from_text(text),
                            ContentPart::Image { media_type, data } => {
                                Part::from_binary_base64(media_type, data.as_str(), None)
                            },
                        })
                        .collect::<Vec<_>>();
                    Message::user(parts)
                },
                ChatMessage::Tool { .. } => {
                    return Err(Error::UnsupportedTools {
                        provider: self.name().into(),
                    });
                },
            });
        }
        Ok(ChatRequest::new(out))
    }

    fn completed(&self, body: &Value) -> bool {
        use GenaiAdapter as A;
        if !body["error"].is_null() {
            return false;
        }
        match self.adapter {
            A::Anthropic => matches!(
                body["stop_reason"].as_str(),
                Some("end_turn" | "stop_sequence")
            ),
            A::Cohere => matches!(
                body["finish_reason"].as_str(),
                Some("COMPLETE" | "complete")
            ),
            A::Gemini => body["candidates"][0]["finishReason"] == "STOP",
            A::OpenAIResp => body["status"] == "completed" && body["incomplete_details"].is_null(),
            A::OpenAI
            | A::BigModel
            | A::DeepSeek
            | A::Fireworks
            | A::Groq
            | A::Mimo
            | A::Nebius
            | A::Ollama
            | A::Together
            | A::Xai
            | A::Zai => body["choices"][0]["finish_reason"] == "stop",
        }
    }

    fn usage(&self, usage: &::genai::chat::Usage) -> Usage {
        let count = |tokens: Option<i32>| tokens.unwrap_or_default().max(0) as u32;
        let details = usage.prompt_tokens_details.as_ref();
        Usage::from_input_tokens(
            self.accounting,
            count(usage.prompt_tokens),
            count(usage.completion_tokens),
            count(details.and_then(|d| d.cached_tokens)),
            count(details.and_then(|d| d.cache_creation_tokens)),
        )
    }
}

fn failure(error: ::genai::Error) -> Error {
    use ::genai::{Error as E, webc::Error as Web};
    let invalid = || Error::DeliveryUnknown;
    match error {
        E::NoAuthData { .. } | E::NoAuthResolver { .. } | E::RequiresApiKey { .. } => {
            Error::Authentication
        },
        E::HttpError { status, body, .. } => {
            transport::inference_status(status, &Default::default(), &body)
        },
        E::WebModelCall { webc_error, .. } | E::WebAdapterCall { webc_error, .. } => {
            match webc_error {
                Web::ResponseFailedStatus {
                    status,
                    body,
                    headers,
                } => transport::inference_status(status, &headers, &body),
                Web::Reqwest(cause) => transport::dispatch_error(cause),
                Web::ResponseFailedInvalidJson { .. }
                | Web::ResponseFailedNotJson { .. }
                | Web::JsonValueExt(_) => invalid(),
            }
        },
        E::WebStream { error, .. } => match error.downcast::<E>() {
            Ok(error) => failure(*error),
            Err(other) => other
                .downcast::<reqwest::Error>()
                .map_or_else(|_| invalid(), |cause| transport::dispatch_error(*cause)),
        },
        E::NoChatResponse { .. } => Error::DeliveryUnknown,
        E::ChatReqHasNoMessages { .. }
        | E::LastChatMessageIsNotUser { .. }
        | E::MessageRoleNotSupported { .. }
        | E::MessageContentTypeNotSupported { .. }
        | E::AdapterNotSupported { .. } => Error::InvalidRequest("unsupported GenAI input".into()),
        E::ChatResponseGeneration { .. }
        | E::ChatResponse { .. }
        | E::StreamParse { .. }
        | E::JsonModeWithoutInstruction
        | E::VerbosityParsing { .. }
        | E::ReasoningParsingError { .. }
        | E::ServiceTierParsing { .. }
        | E::InvalidJsonResponseElement { .. }
        | E::ModelMapperFailed { .. }
        | E::Resolver { .. }
        | E::Internal(_)
        | E::JsonValueExt(_)
        | E::SerdeJson(_) => invalid(),
    }
}

#[async_trait]
impl LlmProvider for GenaiProvider {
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
        let options = ChatOptions::default().with_capture_raw_body(true);
        let response = private(self.client.exec_chat(self.id(), request, Some(&options)))
            .await
            .map_err(failure)?;
        if !response.tool_calls().is_empty()
            || !response
                .captured_raw_body
                .as_ref()
                .is_some_and(|body| self.completed(body))
        {
            return Err(Error::DeliveryUnknown);
        }
        let text = response.texts().concat();
        if text.is_empty() {
            return Err(Error::DeliveryUnknown);
        }
        Ok(CompletionResponse {
            text: Some(text),
            reasoning: response.reasoning_content,
            usage: self.usage(&response.usage),
            tool_calls: vec![],
        })
    }

    fn stream(&self, messages: Vec<ChatMessage>) -> EventStream<'_> {
        use GenaiAdapter as A;
        match self.adapter {
            A::OpenAI
            | A::BigModel
            | A::DeepSeek
            | A::Fireworks
            | A::Groq
            | A::Mimo
            | A::Nebius
            | A::Ollama
            | A::Together
            | A::Xai => return self.chat_stream(messages),
            A::Anthropic => return self.anthropic_stream(messages),
            A::Cohere | A::Gemini | A::OpenAIResp | A::Zai => {},
        }
        let stream = async_stream::try_stream! {
            let request = self.request(&messages, &[])?;
            let options = ChatOptions::default().with_capture_usage(true).with_capture_tool_calls(true);
            let mut response = private(self.client.exec_chat_stream(self.id(), request, Some(&options)))
                .await.map_err(failure)?;
            let mut visible = false;
            while let Some(item) = private(response.stream.next()).await {
                match item.map_err(failure)? {
                    ChatStreamEvent::Start | ChatStreamEvent::ThoughtSignatureChunk(_) => {},
                    ChatStreamEvent::Chunk(chunk) => {
                        if chunk.content.is_empty() { continue; }
                        visible = true;
                        yield StreamEvent::Delta(chunk.content);
                    },
                    ChatStreamEvent::ReasoningChunk(chunk) => {
                        if chunk.content.is_empty() { continue; }
                        yield StreamEvent::ReasoningDelta(chunk.content);
                    },
                    ChatStreamEvent::ToolCallChunk(_) => {
                        Err(Error::DeliveryUnknown)?;
                    },
                    ChatStreamEvent::End(end) => {
                        // Some adapters buffer a tool in the final chunk instead
                        // of emitting a ToolCallChunk before the finish reason.
                        if !visible || end.captured_tool_calls().is_some_and(|calls| !calls.is_empty()) {
                            Err(Error::DeliveryUnknown)?;
                        }
                        let usage = end.captured_usage.as_ref().map(|u| self.usage(u)).unwrap_or_default();
                        yield StreamEvent::Done(usage);
                        return;
                    }
                }
            }
            Err(Error::DeliveryUnknown)?;
        };
        transport::events(stream)
    }
}
