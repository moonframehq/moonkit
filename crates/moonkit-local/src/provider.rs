use {
    crate::{Backend, LocalLlmConfig, Result},
    async_trait::async_trait,
    futures_util::StreamExt,
    moonkit_llm::{
        ChatMessage, CompletionResponse, Error as Failure, EventStream, LlmProvider, StreamEvent,
        ToolCall,
    },
    serde_json::Value,
    std::{
        num::NonZeroU64,
        sync::{Arc, Mutex, MutexGuard},
        time::{SystemTime, UNIX_EPOCH},
    },
    tokio::sync::{Notify, mpsc, oneshot},
};

#[derive(Clone)]
pub(crate) struct Clock {
    read: Arc<dyn Fn() -> NonZeroU64 + Send + Sync>,
    pub idle: Arc<Notify>,
}

impl Clock {
    pub fn new(read: impl Fn() -> NonZeroU64 + Send + Sync + 'static) -> Self {
        Self {
            read: Arc::new(read),
            idle: Arc::new(Notify::new()),
        }
    }
}

pub(crate) fn now() -> NonZeroU64 {
    NonZeroU64::new(
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_secs(),
    )
    .unwrap_or(NonZeroU64::MIN)
}

/// Clones refer to the same serialized worker, queue and activity count.
#[derive(Clone)]
pub struct LocalLlmProvider {
    id: Arc<str>,
    backend: Backend,
    context: u32,
    bytes: u64,
    shared: Arc<Shared>,
}

struct Shared {
    state: Mutex<State>,
    clock: Clock,
}
struct State {
    worker: Option<Worker>,
    active: usize,
    last: NonZeroU64,
}
impl Shared {
    fn lock(&self) -> MutexGuard<'_, State> {
        self.state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }
}

pub(crate) struct Worker {
    pub requests: mpsc::Sender<Request>,
    pub stopped: oneshot::Receiver<()>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Generation {
    Probe,
    Answer,
}

pub(crate) struct Request {
    pub generation: Generation,
    pub messages: Vec<ChatMessage>,
    pub tools: Vec<Value>,
    pub tx: mpsc::Sender<StreamEvent>,
    lease: Lease,
    terminal: oneshot::Sender<StreamEvent>,
}

/// Keeps a shared model resident until the caller finishes using it.
/// Inference also takes its own lease until native processing has stopped.
#[cfg(feature = "lifecycle")]
#[must_use]
pub struct ModelLease {
    model: LocalLlmProvider,
    _lease: Lease,
}

#[cfg(feature = "lifecycle")]
impl std::ops::Deref for ModelLease {
    type Target = LocalLlmProvider;

    fn deref(&self) -> &Self::Target {
        &self.model
    }
}

struct Lease(Arc<Shared>);
impl Drop for Lease {
    fn drop(&mut self) {
        let last = (self.0.clock.read)();
        let mut state = self.0.lock();
        state.active -= 1;
        if state.active != 0 {
            return;
        }
        state.last = last;
        // Notify only after the new deadline can be observed. A disconnected
        // client may have gone away long before native decoding finishes.
        drop(state);
        self.0.clock.idle.notify_one();
    }
}

impl Request {
    pub fn finish(self, result: moonkit_llm::Result<moonkit_llm::Usage>) {
        drop(self.lease);
        let _ = self.terminal.send(match result {
            Ok(usage) => StreamEvent::Done(usage),
            Err(error) => StreamEvent::Error(error),
        });
    }
}

impl LocalLlmProvider {
    /// Start a worker and return only after successful model loading.
    pub async fn from_config(config: LocalLlmConfig) -> Result<Self> {
        Self::load(config, Clock::new(now)).await
    }

    pub(crate) async fn load(config: LocalLlmConfig, clock: Clock) -> Result<Self> {
        config.validate()?;
        let backend = config.backend;
        let id = Arc::from(config.model_id.as_str());
        let (worker, context, bytes) = start(config).await?;
        Ok(Self::from_worker(
            id, backend, worker, context, bytes, clock,
        ))
    }

    pub(crate) fn from_worker(
        id: Arc<str>,
        backend: Backend,
        worker: Worker,
        context: u32,
        bytes: u64,
        clock: Clock,
    ) -> Self {
        let state = State {
            worker: Some(worker),
            active: 0,
            last: (clock.read)(),
        };
        Self {
            id,
            backend,
            context,
            bytes,
            shared: Arc::new(Shared {
                state: Mutex::new(state),
                clock,
            }),
        }
    }

    #[must_use]
    pub fn backend_type(&self) -> Backend {
        self.backend
    }

    #[must_use]
    pub fn model_size_bytes(&self) -> u64 {
        if self.is_loaded() {
            self.bytes
        } else {
            0
        }
    }

    #[must_use]
    pub fn is_loaded(&self) -> bool {
        self.shared
            .lock()
            .worker
            .as_ref()
            .is_some_and(|w| !w.requests.is_closed())
    }

    #[cfg(feature = "lifecycle")]
    pub(crate) fn state(&self) -> moonkit_provider_setup::local::ModelState {
        use moonkit_provider_setup::local::ModelState;
        let state = self.shared.lock();
        if state.worker.as_ref().is_none_or(|w| w.requests.is_closed()) {
            return ModelState::Unloaded;
        }
        if state.active > 0 {
            return ModelState::Active {
                memory_bytes: self.bytes,
            };
        }
        ModelState::Idle {
            memory_bytes: self.bytes,
            last_activity: state.last,
        }
    }

    /// Revoke outstanding handles when no request owns a lease, then wait
    /// asynchronously for the native worker to release the weights.
    pub async fn unload(&self) -> bool {
        self.stop(None).await
    }

    pub(crate) async fn stop(&self, last: Option<NonZeroU64>) -> bool {
        let worker = {
            let mut state = self.shared.lock();
            if state.active != 0 || last.is_some_and(|v| v != state.last) {
                return false;
            }
            state.worker.take()
        };
        let Some(worker) = worker else {
            return false;
        };
        drop(worker.requests);
        let _ = worker.stopped.await;
        true
    }

    #[cfg(feature = "lifecycle")]
    pub(crate) fn reserve(&self) -> Option<ModelLease> {
        let (_, lease) = self.acquire().ok()?;
        Some(ModelLease {
            model: self.clone(),
            _lease: lease,
        })
    }

    fn acquire(&self) -> moonkit_llm::Result<(mpsc::Sender<Request>, Lease)> {
        let mut state = self.shared.lock();
        let worker = state.worker.as_ref().ok_or(Failure::Unavailable)?;
        if worker.requests.is_closed() {
            return Err(Failure::Unavailable);
        }
        let tx = worker.requests.clone();
        state.active += 1;
        Ok((tx, Lease(self.shared.clone())))
    }
}

async fn start(config: LocalLlmConfig) -> Result<(Worker, u32, u64)> {
    match config.backend {
        #[cfg(feature = "gguf")]
        Backend::Gguf => crate::gguf::start(config).await,
        #[cfg(not(feature = "gguf"))]
        Backend::Gguf => Err(crate::Error::BackendUnavailable(Backend::Gguf)),
        #[cfg(feature = "mlx")]
        Backend::Mlx => crate::mlx::start(config).await,
        #[cfg(not(feature = "mlx"))]
        Backend::Mlx => Err(crate::Error::BackendUnavailable(Backend::Mlx)),
    }
}

#[async_trait]
impl LlmProvider for LocalLlmProvider {
    fn name(&self) -> &str {
        "local-llm"
    }

    fn id(&self) -> &str {
        &self.id
    }

    fn context_window(&self) -> u32 {
        self.context
    }

    fn supports_tools(&self) -> bool {
        self.backend == Backend::Gguf
    }

    async fn probe(&self) -> moonkit_llm::Result<()> {
        // The worker stops at the first piece. Keep the receiver alive until
        // it acknowledges the stop, since dropping a live MLX stream kills it.
        let mut events = self.generate(vec![ChatMessage::user("ping")], vec![], Generation::Probe);
        while let Some(event) = events.next().await {
            match event {
                StreamEvent::Done(_) => return Ok(()),
                StreamEvent::Error(error) => return Err(error),
                StreamEvent::Delta(_)
                | StreamEvent::ReasoningDelta(_)
                | StreamEvent::ProviderRaw(_)
                | StreamEvent::ToolCallStart { .. }
                | StreamEvent::ToolCallArgumentsDelta { .. }
                | StreamEvent::ToolCallComplete { .. } => continue,
            }
        }
        Err(Failure::UnexpectedEof)
    }

    async fn complete(
        &self,
        messages: &[ChatMessage],
        tools: &[Value],
    ) -> moonkit_llm::Result<CompletionResponse> {
        let mut events = self.stream_with_tools(messages.to_owned(), tools.to_owned());
        let mut text = String::new();
        let mut calls = Vec::new();
        let mut pending = None;
        while let Some(event) = events.next().await {
            match event {
                StreamEvent::Delta(chunk) => text.push_str(&chunk),
                StreamEvent::ToolCallStart {
                    id, name, index, ..
                } => pending = Some((index, id, name, String::new())),
                StreamEvent::ToolCallArgumentsDelta { index, delta } => {
                    let Some((i, _, _, raw)) = &mut pending else {
                        return Err(Failure::UnexpectedEof);
                    };
                    if *i != index {
                        return Err(Failure::UnexpectedEof);
                    }
                    raw.push_str(&delta);
                },
                StreamEvent::ToolCallComplete { index } => {
                    let Some((i, id, name, raw)) = pending.take() else {
                        return Err(Failure::UnexpectedEof);
                    };
                    if index != i {
                        return Err(Failure::UnexpectedEof);
                    }
                    let arguments = serde_json::from_str(&raw)
                        .map_err(|_| Failure::Protocol("invalid local tool arguments".into()))?;
                    calls.push(ToolCall {
                        id,
                        name,
                        arguments,
                        argument_diagnostic: None,
                        metadata: None,
                    });
                },
                StreamEvent::Done(usage) => {
                    if pending.is_some() {
                        return Err(Failure::UnexpectedEof);
                    }
                    return Ok(CompletionResponse {
                        text: (!text.is_empty()).then_some(text),
                        tool_calls: calls,
                        usage,
                        reasoning: None,
                    });
                },
                StreamEvent::Error(error) => return Err(error),
                StreamEvent::ProviderRaw(_) | StreamEvent::ReasoningDelta(_) => continue,
            }
        }
        Err(Failure::UnexpectedEof)
    }

    fn stream(&self, messages: Vec<ChatMessage>) -> EventStream<'_> {
        self.stream_with_tools(messages, Vec::new())
    }

    fn stream_with_tools(&self, messages: Vec<ChatMessage>, tools: Vec<Value>) -> EventStream<'_> {
        self.generate(messages, tools, Generation::Answer)
    }
}

impl LocalLlmProvider {
    fn generate(
        &self,
        messages: Vec<ChatMessage>,
        tools: Vec<Value>,
        generation: Generation,
    ) -> EventStream<'_> {
        Box::pin(async_stream::stream! {
            if !self.supports_tools() && !tools.is_empty(){
                yield StreamEvent::Error(Failure::UnsupportedTools{provider:self.name().into()});
                return;
            }
            let Ok((queue,lease))=self.acquire() else{
                yield StreamEvent::Error(Failure::Unavailable);
                return;
            };
            let (tx,mut rx)=mpsc::channel(8);
            let (terminal,done)=oneshot::channel();
            if queue.send(Request{generation,messages,tools,tx,lease,terminal}).await.is_err(){
                yield StreamEvent::Error(Failure::Unavailable);
                return;
            }
            drop(queue);
            while let Some(event)=rx.recv().await {
                yield event;
            }
            yield done.await.unwrap_or(StreamEvent::Error(Failure::UnexpectedEof));
        })
    }
}
