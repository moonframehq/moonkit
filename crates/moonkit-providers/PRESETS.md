# Native presets

Use the `http` feature and the approved, versioned API root from setup.
Construct a separate `Endpoint` for each account, grant and destination.
Apply `with_preset` to the canonical settings ID, then attach any verified
account or device ID before calling `model` with the raw model ID. The first
argument to `Endpoint::new` remains the instance alias. Setup and the host
handle sign-in, refresh, URL approval, routing between models and local-only
restrictions. The transport never opens an account file.

## Catalog and wire behavior

The rows follow Moonkit setup's catalog, including the two configuration-only
presets in Moltis and the separate custom endpoint option. Chat means the
OpenAI-compatible `chat/completions` route. Models means a live `GET models`
relative to the root. Static means that `fallback_models(id)` supplies
suggestions separately. A live error or empty list remains visible to the
caller. Neither a listing nor a static suggestion proves inference access.
Pass verified live metadata through `Provider::with_capabilities` when
selecting a model. Otherwise capabilities use model and preset heuristics.

The evidence column names modules in [tests/http](tests/http). The shared
Chat fixture gates the second packet on receipt of the first text delta
and checks final usage. It does not certify a vendor's entire API.
`parity::preset_tool_requests_follow_model_catalog_policies` also captures
outgoing schemas, sender names, reasoning and system messages on loopback.

| Preset | Discovery | Native transport and limits | Fixture evidence |
| --- | --- | --- | --- |
| `openai-codex` | Models with `client_version=1.0.0`, static | Responses SSE with bearer, account, originator and beta headers. Uses instructions, disabled storage, optional session cache key and reasoning effort. Requests encrypted reasoning and surfaces summaries. Completion collects the stream. Image generation has a separate SSE method. | `backends`, `continuity`, `parity` |
| `github-copilot` | Models with nested context limits, static | Exchanged bearer and editor headers. Known Responses-only models bypass Chat. The approved Copilot domain selects individual or enterprise framing. Enterprise completions collect a stream. See replay rules below. | `copilot`, `backends`, `parity` |
| `anthropic` | Paginated Models with escaped cursors, static | Messages with API version and `x-api-key`. Supports thinking budgets, tool blocks and ephemeral system and final user cache hints. Forced tool choice with thinking returns an error. Paused server turns require host handling. | `backends`, `continuity`, `parity`, `presets` |
| `openai` | Models, static | Chat by default. Tools with explicit reasoning effort or GPT-6 and newer use Responses. The host can select Responses explicitly. | `presets` and shared Responses fixtures |
| `gemini` | Models, static | Chat through the Google OpenAI-compatible root. Strict tools default off. Tool history carries thought signatures. | `presets`, `continuity`, `parity` |
| `groq` | Models | Chat with support for `x_groq.usage`. | `presets` shared Chat stream |
| `xai` | Models | Chat with shared tool, reasoning and usage handling. | `presets` shared Chat stream |
| `deepseek` | Models, static | Chat with thinking controls, reasoning replay for V4 and Flash and separate cache hits and misses when prompt totals are absent. | `presets`, `policies`, `parity` |
| `fireworks` | Models, static | Chat removes null enum entries. Kimi routes replay reasoning and disable strict tools. | `presets`, `parity` |
| `mistral` | Models, static | Chat omits sender names. Requests on one endpoint and its clones are spaced by 1.25 seconds. | `presets`, `parity` for names. Pacing from source |
| `openrouter` | Models | Chat with strict tools off by default and cache hints for Anthropic models. | `presets`, `policies`, `parity` |
| `cerebras` | Models, static | Chat with shared tool, reasoning and usage handling. | `presets` shared Chat stream |
| `minimax` | Static only | Chat inlines system text in the first user message and omits names. Flash M3.1 replays available reasoning. Discovery returns `NoModels` locally. | `presets`, `parity` |
| `moonshot` | Models, static | Chat replays reasoning with tool history. Configured effort maps to maximum. | `presets`, `parity` |
| `zai` | Models, static | Chat with thinking controls and optional reasoning replay on GLM-5.2 and GLM-5.3. | `presets`, `parity` |
| `zai-code` | Models, static | Same GLM policy and catalog, with the separate approved coding root and credential. | `presets`, `parity` |
| `venice` | Models | Chat with shared tool, reasoning and usage handling. | `presets` shared Chat stream |
| `nearai` | `model/list` | Chat omits tool strictness and reasoning effort. Listings prioritize verifiable models, filter non-chat modalities and advertise tools and reasoning as unavailable. | `presets`, `policies`, `parity` with explicit tool override |
| `ollama` | `/api/tags` and `/api/show` | Chat under `/v1`, optional key, single leading system message for Qwen. Use live model metadata for tools and vision. | `presets`, `backends`, `parity` |
| `lmstudio` | Models | Chat under the local compatibility root with optional key. | `presets` shared Chat stream |
| `kimi-code` | Models when available, static | Chat maps configured effort to maximum. Supply the device ID only for OAuth. API keys omit the OAuth device headers. | `presets`, `policies`, `parity` |
| `opencode-zen` | Models, static | GPT models use Responses, Claude uses Messages with `x-api-key`, others use Chat. | `presets` tests three model routes |
| `deepinfra` | Models, static | Configuration-only in Moltis. Uses Chat. | `presets` shared Chat stream |
| `alibaba-coding` | Models, static | Configuration-only in Moltis. Uses Chat with a single leading system message for Qwen. | `presets`, `parity` |
| `local-llm` | Local registry | Also called `local` in settings. This crate supplies model format and capability helpers. Loading, inference and lifecycle belong to the separate local backend. | No HTTP transport |
| `custom` | Models or manual ID | Chat by default. Explicit Responses and Messages are available. The host supplies the exact approved root and optional credential. No static catalog. | `main`, `continuity`, `parity`, `websocket` |

## Comparison with Moltis

The source references below are relative to Moltis `crates/providers/src`.

- `model_catalogs.rs`, `openai/provider/request.rs` and
  `openai_compat/provider.rs` supply the preset policies, history conversion
  and schema rules. Responses retains the flat sorted tool prefix. Moonkit
  also applies the selected strictness and enum policy to Responses.
  Duplicate names after activation filtering fail before dispatch.
  Legacy single `function_call` messages without modern tool IDs cannot
  be safely paired with a result and end the turn.
- `anthropic.rs`, `openai_codex.rs`, `openai_codex/request.rs` and
  `openai/provider/websocket.rs` provide the Messages and Responses wire
  formats. Moonkit accepts recognized SSE event names when the discriminator
  is absent and rejects conflicts. It reports cache counters separately
  and keeps signatures and encrypted items in scoped history. Raw frames
  remain private.
  A Chat provider may repeat the same identity and signature with an argument
  fragment. Unindexed parallel calls need a single opening array. Further
  fragments must select a specific call.
- `github_copilot/discovery.rs`, `openai_codex/catalog.rs`, `nearai.rs`,
  `ollama.rs` and `opencode_zen.rs` inform discovery and routing.
  Moonkit uses advertised positive token limits, explicit tool and vision
  flags, image modalities and supported parameters. A nonempty list of
  supported parameters is treated as authoritative for tools. Missing
  fields use inference with the preset's context fallback. Discovery cannot
  select a different destination or clear Copilot's mandatory Responses
  route. Hosts choose whether to apply these capabilities.
- A successful HTTP status alone cannot prove a working model. JSON probes
  accept a small output budget ending in `length`, `max_tokens` or
  `max_output_tokens`. Explicit failed or cancelled Responses do not pass.
  Stream-only probes return on first text or successful completion. They
  cannot diagnose errors arriving after that point.
- Moltis `genai_provider.rs` and `async_openai_provider.rs` ignore supplied
  tool definitions. Moonkit rejects SDK tool requests and tool history
  locally. The `sdk` and `flow` fixtures cover Chat, with separate GenAI
  Anthropic fixtures. Native Gemini and Cohere framing remains SDK-owned
  and unverified here. GenAI OpenAIResp streaming and the hard-coded Zai
  destination are unavailable. Async-openai requires standard Chat chunk
  fields. See [adapter limits](README.md#optional-sdk-adapters).

## Completion, cancellation and replay

- Native SSE needs `[DONE]` for Chat, `response.completed` for Responses and
  `message_stop` for Messages. Premature EOF, explicit failure and truncation
  fail the turn. Text, reasoning, tool starts and argument fragments arrive
  progressively. Treat them as provisional. Execute tools only after
  `Done`. A successful stream requires complete JSON object arguments and
  unambiguous call identities. Nonstreaming completions preserve argument
  diagnostics for the runner to reject before execution.
- Text inference uses a pull-based reader. The SSE parser bounds an open
  line plus buffered data to 8 MiB. Responses WebSockets bound each frame
  and reassembled message to 8 MiB. Native tools allow up to 1,024 calls,
  8 MiB of aggregate argument fragments including finished calls, and 8 MiB
  of names, call IDs and Chat signatures per response. Stream-only background
  completions collect at most 16 MiB of visible text plus reasoning.
  The active response is released before the caller receives a terminal
  event. A slow caller never has to poll again to trigger cleanup.
- Chat preserves Gemini thought signatures from the opening tool fragment.
  Custom Chat replays explicit `reasoning_content` received before tool start
  unless disabled with `with_reasoning_content(false)`. Messages preserves
  signed thinking and redacted blocks preceding tool use. Responses preserves
  encrypted reasoning items preceding function calls. Each continuation is
  scoped to [private typed history](README.md#private-history).
- Opaque blocks travel on tool starts. They require a subsequent tool in that
  reply. There is no server-side response ID chain. Late signatures, late
  encrypted blocks for an already opened tool and conflicting text snapshots
  interrupt the turn. Compatible unsigned thinking can still be displayed.
  Interleaved visible assistant text is coalesced in the typed message.
- Input usage excludes reported cache reads and writes. Cumulative snapshots
  retain previous fields. Anthropic cache creation totals take precedence over
  the sum of five-minute and one-hour buckets. Missing usage counts default
  to zero. Short and long caching use the same ephemeral hints on
  Messages. A host must enforce its own deadline and cancellation. Dropping
  the stream releases the active response or socket. The provider may still
  have received the request.
- The native client disables redirects and implicit HTTP retries. With
  `websocket`, explicit WebSocket use requires a compatible Responses route.
  Auto can use SSE on an unsupported route or failed connection setup.
  Sending `response.create` ends that fallback opportunity even if no output
  arrives. Only successfully completed sockets are eligible for reuse.
  A pool keeps up to four idle sockets. Each expires after 55 seconds idle
  or five minutes from creation, whichever comes first. Checked-out sockets
  have no pool timer. A queued close or unexpected payload at checkout
  invalidates the old socket before sending the next request.
- Copilot retries once on the same root through Responses when Chat returns
  HTTP 400 with structured code or type `unsupported_api_for_model`.
  A message string alone cannot trigger the switch. HTTP 421 is returned to
  the host. Only use `with_copilot_enterprise` to force enterprise framing
  for a separately approved proxy.
- Mistral allows two rate-limit retries before accepting a stream, with a
  maximum wait of 30 seconds each. Longer server cooldowns go directly to the host. The transport never switches accounts
  or replays a partially received generation. Hosts must apply the same
  restriction to runner retries, tool effects and model fallback.
- Moonkit distinguishes a failed connection before sending (`NotSent`)
  from a lost inference reply (`DeliveryUnknown`). A write failure, HTTP
  408 or 5xx, an interrupted body or an empty stream can all follow a
  billable request. This applies before the first token and while tool
  arguments are buffered. The harness reports an interruption and stops.
  A protocol violation also ends the attempt.
- An HTTP 429 rejection can allow bounded retry. A rate limit, context
  failure or other rejection inside a successful response cannot authorize
  another generation. An accepted reply reporting context exhaustion returns
  `ContextLengthInterrupted`, including after partial output. Only a proven
  pre-generation rejection (`ContextLengthExceeded`) allows compaction
  and resubmission. The same rules apply when using the SDK adapters. Discarding
  an in-flight response cannot cancel work already performed remotely.

## Verification scope

Run `cargo test --locked --offline -p moonkit-providers --all-features`.
The tests use synthetic credentials and loopback servers with gated token
delivery. They exercise request shapes and stream handling locally. Live
model availability, account permissions, billing, service-specific error
messages and UI behavior remain unverified. The [optional SDK adapters](README.md#optional-sdk-adapters)
have separate protocol and tool limitations.
