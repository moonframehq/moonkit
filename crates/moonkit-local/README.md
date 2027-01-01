# moonkit-local

Model inference adapted from Moltis `local_llm` and `local_gguf` at
`81e2eba2`. See [the upstream notice](LICENSE-MOLTIS.md). Use the shared
`moonkit_llm::LlmProvider` interface for both completion and streaming.

| Feature | What it enables |
| --- | --- |
| Default (empty) | Validate settings, resolve registry defaults and format chat prompts without a runtime |
| `gguf` | llama.cpp CPU inference, optional GPU offload, device discovery and grammar-constrained tools |
| `mlx` | A private Apple Silicon MLX-LM subprocess for streaming text |
| `lifecycle` | RAM and backend detection, plus `LocalHost` with either inference feature, using `moonkit-provider-setup/local-models` |

## Load an approved local model

Run under a Tokio runtime. MLX also needs process I/O and timers enabled.
Use a private cache with trusted, verified files. The host manages downloads,
resource limits, timeouts and approval. This crate never downloads weights.

```rust
use moonkit_local::{Backend, LocalLlmConfig, LocalLlmProvider};

async fn load(path: &std::path::Path) -> moonkit_local::Result<LocalLlmProvider> {
    let mut config = LocalLlmConfig::new("custom", path, Backend::Gguf);
    config.context_size = Some(4096);
    config.temperature = 0.0;
    LocalLlmProvider::from_config(config).await
}
```

Pass this provider to the harness, or call `stream` or `stream_with_tools`
and consume events through `Done` or `Error`. Dropping the stream cancels
generation. Each model serializes requests with bounded input and output
channels. Clones share the worker. `LazyLocalLlmProvider::new(config)?`
defers loading to first use and retries failed or revoked loads.

For a shared service, create one `LocalHost::default()` per profile. Pass a
clone to `moonkit_provider_setup::local::ModelLifecycleManager::new`. After
`load_model` succeeds, call `host.checkout(entry)?` for a request. The lease
pins the exact registration even before the first poll. A plain
`host.provider(id)` clone can be revoked. The manager handles unload and
removal. Recompute its next idle deadline when `host.idle_changed().await`
wakes the scheduler after the final lease drops. Active and queued requests
hold leases through native processing, including cancellation. Idle eviction
rechecks the last activity before revoking handles. Removed models stay on
disk. Cancelling a GGUF load leaves it unpublished. Further GGUF loads wait
for the existing native load to finish and release memory.

Oversized prompts return `ContextLengthExceeded`. Running out of context
during generation returns `ContextLengthInterrupted`, including from
`complete`. Never replay the latter automatically.

## Tool history and usage

GGUF accepts flat tool definitions and OpenAI function wrappers with a name
and an object parameter schema. The lazy grammar recognizes one fenced
`tool_call` block per response. Both streaming and completion use the same
decoder. Without tools the provider forwards fences as ordinary text, so a
host can apply its own text parser or disable execution.

Assistant history includes each call ID alongside its fenced JSON. Tool
results carry the same ID, including when several results arrive out of
order. ChatML (including Auto) and Llama 3 use the tool role. Mistral and
DeepSeek carry labelled JSON results in the user instruction because their
templates omit the tool role. Literal role markers and fences in structured
data are JSON escaped. No model-supplied template code runs.

GGUF input usage counts the tokenized prompt, including schemas and history.
Output usage includes pieces consumed by the tool parser and excludes EOS.
Dispatch tools only after a successful terminal event. A partial call cut
off at the context limit produces an error.

## Backend limits

- GGUF builds require CMake, a C++ compiler and libclang. The default is zero
  GPU layers. The pinned llama.cpp bindings enable Metal on Apple Silicon.
  If CMake finds Homebrew OpenSSL 4, set
  `CMAKE_DISABLE_FIND_PACKAGE_OpenSSL=TRUE` before the first build. The
  pinned llama.cpp HTTP client is incompatible with OpenSSL 4. Moonkit
  downloads models through reqwest with rustls.
  CUDA and Vulkan require an application build enabling the respective
  feature on the same version of `llama-cpp-2`. Check
  `detect_runtime_support().await` for available accelerators. Generation
  checks cancellation between prompt batches and between tokens. The model
  byte counts exclude context and scratch allocations.
- MLX requires arm64 macOS and an isolated Python installation with
  [MLX-LM](https://github.com/ml-explore/mlx-lm) supporting
  `load(..., trust_remote_code=False)` and `stream_generate`. Use the Homebrew
  mlx-lm environment or set `config.mlx_python` to a trusted absolute
  interpreter path for direct loads. The host adapter checks the Homebrew
  and standard interpreter paths. The worker script is embedded in the
  executable. It needs no adjacent source or Python search path. A probe
  runs the same isolated interpreter, imports the worker dependencies and
  checks the loader and sampler signatures before advertising MLX. Python
  and MLX-LM must be installed separately. CLI-only installs are unsupported.
  Provide a local directory with a built-in architecture, tokenizer files
  and safetensors. The worker disables Hub access, rejects custom model code
  and receives prompts through stdin. Cancelling active generation kills
  the worker. Reload through the manager or a lazy provider before reuse.
- Both backends use the shared sanitized text templates and reject images.
  Custom models default to ChatML. Set `chat_template` for another supported
  format. Only GGUF accepts tools. The grammar restricts names and JSON
  structure. The runner must validate arguments against the tool schema
  and obtain authorization. Forced tool choice is unsupported.
- Generation limits return an error when output would be truncated. A stream
  may already have yielded text. Treat only `Done` as successful completion.

## Offline tests

`cargo test --locked --offline -p moonkit-local --all-features` builds and
runs synthetic one-layer models through llama.cpp. Tests cover all five
template settings, stream and completion usage, out-of-order tool history,
cancelled work, oversized results and interrupted calls. Unix MLX protocol tests
use Python 3 with synthetic modules. They exercise the worker script and
private pipes without MLX hardware or model downloads.
