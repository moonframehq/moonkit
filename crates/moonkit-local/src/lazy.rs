use {
    crate::{Backend, LocalLlmConfig, LocalLlmProvider, Result},
    async_trait::async_trait,
    futures_util::StreamExt,
    moonkit_llm::{ChatMessage, CompletionResponse, Error, EventStream, LlmProvider, StreamEvent},
    serde_json::Value,
    std::sync::{
        Arc,
        atomic::{AtomicU32, Ordering},
    },
    tokio::sync::Mutex,
};

/// Register a provider without reading weights. Concurrent first requests
/// share a single load. Failed loads can be retried on the next request.
pub struct LazyLocalLlmProvider {
    config: LocalLlmConfig,
    inner: Mutex<Option<LocalLlmProvider>>,
    context: AtomicU32,
}

impl LazyLocalLlmProvider {
    pub fn new(config: LocalLlmConfig) -> Result<Self> {
        config.validate()?;
        Ok(Self {
            context: AtomicU32::new(config.context_window()),
            config,
            inner: Mutex::new(None),
        })
    }

    /// Obtain a shared handle for explicit unload or backend inspection.
    pub async fn ensure_loaded(&self) -> Result<LocalLlmProvider> {
        let mut guard = self.inner.lock().await;
        if let Some(provider) = guard.as_ref().filter(|model| model.is_loaded()) {
            return Ok(provider.clone());
        }
        let provider = LocalLlmProvider::from_config(self.config.clone()).await?;
        self.context
            .store(provider.context_window(), Ordering::Relaxed);
        *guard = Some(provider.clone());
        Ok(provider)
    }

    async fn model(&self) -> moonkit_llm::Result<LocalLlmProvider> {
        self.ensure_loaded()
            .await
            .map_err(|e| Error::Transport(Arc::new(e)))
    }
}

#[async_trait]
impl LlmProvider for LazyLocalLlmProvider {
    fn name(&self) -> &str {
        "local-llm"
    }

    fn id(&self) -> &str {
        &self.config.model_id
    }

    fn supports_tools(&self) -> bool {
        self.config.backend == Backend::Gguf
    }

    fn context_window(&self) -> u32 {
        // Keep the last measured bound during a reload. A contended load
        // lock must not temporarily expand a 2K model to the 8K default.
        self.context.load(Ordering::Relaxed)
    }

    async fn probe(&self) -> moonkit_llm::Result<()> {
        self.model().await?.probe().await
    }

    async fn complete(
        &self,
        messages: &[ChatMessage],
        tools: &[Value],
    ) -> moonkit_llm::Result<CompletionResponse> {
        self.model().await?.complete(messages, tools).await
    }

    fn stream(&self, messages: Vec<ChatMessage>) -> EventStream<'_> {
        self.stream_with_tools(messages, Vec::new())
    }

    fn stream_with_tools(&self, messages: Vec<ChatMessage>, tools: Vec<Value>) -> EventStream<'_> {
        Box::pin(async_stream::stream! {
            let model=match self.model().await{
                Ok(model)=>model,
                Err(error)=>{yield StreamEvent::Error(error);return;}
            };
            let mut stream=model.stream_with_tools(messages,tools);
            while let Some(event)=stream.next().await{yield event;}
        })
    }
}
