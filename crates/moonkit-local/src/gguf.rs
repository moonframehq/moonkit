//! One thread owns a model, all its contexts and its destructor. The Rust
//! backend is a process-wide initialization guard shared across models.
use {
    crate::{
        Error, LocalLlmConfig, Result,
        provider::{Request, Worker},
        tools::{Output, Prompt},
    },
    llama_cpp_2::{
        context::params::LlamaContextParams,
        llama_backend::LlamaBackend,
        llama_batch::LlamaBatch,
        model::{AddBos, LlamaModel, params::LlamaModelParams},
        sampling::LlamaSampler,
    },
    moonkit_llm::{Error as Failure, Usage},
    moonkit_providers::local::ChatTemplateStreamFilter,
    std::{
        num::NonZeroU32,
        sync::{
            OnceLock,
            atomic::{AtomicU64, Ordering},
        },
    },
    tokio::sync::{Semaphore, mpsc, oneshot},
};

// The native loader cannot be interrupted by dropping its Rust future.
// Keep its permit on the loading thread, even after a client disconnects.
static LOAD: Semaphore = Semaphore::const_new(1);
static BYTES: AtomicU64 = AtomicU64::new(0);
static BACKEND: OnceLock<Option<LlamaBackend>> = OnceLock::new();

pub(crate) fn backend() -> Result<&'static LlamaBackend> {
    BACKEND
        .get_or_init(|| {
            let mut backend = LlamaBackend::init().ok()?;
            backend.void_logs();
            Some(backend)
        })
        .as_ref()
        .ok_or(Error::BackendUnavailable(crate::Backend::Gguf))
}

/// Sum of loaded model tensor sizes. Context and scratch memory are separate.
#[must_use]
pub fn loaded_llama_model_bytes() -> u64 {
    BYTES.load(Ordering::Relaxed)
}

struct Model {
    weights: LlamaModel,
    config: LocalLlmConfig,
    context: u32,
    backend: &'static LlamaBackend,
}

impl Drop for Model {
    fn drop(&mut self) {
        BYTES.fetch_sub(self.weights.size(), Ordering::Relaxed);
    }
}

pub(crate) async fn start(config: LocalLlmConfig) -> Result<(Worker, u32, u64)> {
    start_with(move || Model::load(config)).await
}

async fn start_with(
    load: impl FnOnce() -> Result<Model> + Send + 'static,
) -> Result<(Worker, u32, u64)> {
    let permit = LOAD.acquire().await.map_err(|_| Error::WorkerStopped)?;
    let (requests, mut rx) = mpsc::channel::<Request>(1);
    let (ready, loaded) = oneshot::channel();
    let (stop, stopped) = oneshot::channel();
    std::thread::Builder::new()
        .name("moonkit-gguf".into())
        .spawn(move || {
            let native_load = permit;
            if ready.is_closed() {
                return;
            }
            let model = match load() {
                Ok(model) => model,
                Err(error) => {
                    let _ = ready.send(Err(error));
                    return;
                },
            };
            if ready
                .send(Ok((model.context, model.weights.size())))
                .is_err()
            {
                return;
            }
            drop(native_load);
            while let Some(request) = rx.blocking_recv() {
                if request.tx.is_closed() {
                    continue;
                }
                let result = model.generate(&request);
                request.finish(result);
            }
            drop(model);
            let _ = stop.send(());
        })?;
    let (context, bytes) = loaded.await.map_err(|_| Error::WorkerStopped)??;
    Ok((Worker { requests, stopped }, context, bytes))
}

impl Model {
    fn load(config: LocalLlmConfig) -> Result<Self> {
        let backend = backend()?;
        if config.gpu_layers > 0 && !backend.supports_gpu_offload() {
            return Err(Error::GpuUnavailable);
        }
        if !config.model_path.is_file() {
            return Err(Error::InvalidConfig);
        }
        let params = LlamaModelParams::default().with_n_gpu_layers(config.gpu_layers);
        let weights = LlamaModel::load_from_file(backend, &config.model_path, &params)
            .map_err(|e| Error::Load(Box::new(e)))?;
        let context = config.context_window().min(weights.n_ctx_train());
        if context == 0 {
            return Err(Error::InvalidConfig);
        }
        BYTES.fetch_add(weights.size(), Ordering::Relaxed);
        Ok(Self {
            weights,
            config,
            context,
            backend,
        })
    }

    fn generate(&self, request: &Request) -> moonkit_llm::Result<Usage> {
        const BATCH: usize = 512;
        let model = &self.weights;
        let prompt = Prompt::new(&self.config, request)?;
        // These templates already serialize a beginning-of-sequence token.
        use crate::ChatTemplateHint;
        let bos = match self.config.template() {
            ChatTemplateHint::Auto | ChatTemplateHint::ChatML => AddBos::Always,
            ChatTemplateHint::Llama3 | ChatTemplateHint::Mistral | ChatTemplateHint::DeepSeek => {
                AddBos::Never
            },
        };
        if request.tx.is_closed() {
            return Err(Failure::Cancelled);
        }
        let tokens = model.str_to_token(&prompt.text, bos).map_err(native)?;
        if request.tx.is_closed() {
            return Err(Failure::Cancelled);
        }
        if tokens.is_empty() || tokens.len() >= self.context as usize {
            return Err(Failure::ContextLengthExceeded);
        }
        let input_tokens = tokens.len() as u32;
        let params = LlamaContextParams::default()
            .with_n_ctx(NonZeroU32::new(self.context))
            .with_n_batch(BATCH as u32);
        let mut ctx = model.new_context(self.backend, params).map_err(native)?;
        let mut batch = LlamaBatch::new(BATCH, 1);
        for (i, chunk) in tokens.chunks(BATCH).enumerate() {
            if request.tx.is_closed() {
                return Err(Failure::Cancelled);
            }
            batch.clear();
            for (j, &token) in chunk.iter().enumerate() {
                let pos = i * BATCH + j;
                batch
                    .add(token, pos as i32, &[0], pos + 1 == tokens.len())
                    .map_err(native)?;
            }
            ctx.decode(&mut batch).map_err(native)?;
        }
        let mut samplers = Vec::new();
        if let Some(grammar) = &prompt.grammar {
            samplers.push(
                LlamaSampler::grammar_lazy(model, grammar, "root", ["```tool_call"], &[])
                    .map_err(native)?,
            );
        }
        if self.config.temperature == 0. {
            samplers.push(LlamaSampler::greedy());
        } else {
            samplers.push(LlamaSampler::temp(self.config.temperature));
            samplers.push(LlamaSampler::dist(42));
        }
        let mut sampler = LlamaSampler::chain_simple(samplers);
        let mut decoder = encoding_rs::UTF_8.new_decoder();
        let mut filter = ChatTemplateStreamFilter::new();
        let mut output = Output::new(&request.tx, &prompt.names, &request.messages);
        let mut output_tokens = 0;
        loop {
            if request.tx.is_closed() {
                return Err(Failure::Cancelled);
            }
            // llama_sampler_sample also accepts the sampled token. A second
            // accept would advance the grammar twice for each generated token.
            let token = sampler.sample(&ctx, batch.n_tokens() - 1);
            if model.is_eog_token(token) {
                break;
            }
            if output_tokens >= self.config.max_tokens {
                return Err(Failure::Protocol("local generation limit reached".into()));
            }
            let pos = input_tokens + output_tokens;
            if pos >= self.context {
                return Err(Failure::ContextLengthInterrupted);
            }
            output_tokens += 1;
            let piece = model
                .token_to_piece(token, &mut decoder, true, None)
                .map_err(native)?;
            let (text, stop) = filter.push(&piece);
            output.push(&text)?;
            if stop || request.generation == crate::provider::Generation::Probe {
                break;
            }
            batch.clear();
            batch.add(token, pos as i32, &[0], true).map_err(native)?;
            ctx.decode(&mut batch).map_err(native)?;
        }
        output.push(&filter.finish())?;
        output.finish()?;
        Ok(Usage {
            input_tokens,
            output_tokens,
            ..Usage::default()
        })
    }
}

fn native(error: impl std::error::Error + Send + Sync + 'static) -> Failure {
    Failure::Transport(std::sync::Arc::new(error))
}

#[cfg(test)]
mod tests;
