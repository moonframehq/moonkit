# moonkit-providers

The default build exposes model catalogs, capability inference and local model
format helpers. The `http` feature adds discovery, inference, streaming,
native tools, cache policies and provider-specific headers through `Endpoint`.
The `websocket` feature adds pooled Responses streaming. Use these paths for
the full Moonkit tool protocol and for OAuth presets.
See [Native presets](PRESETS.md) for routing, discovery, replay and limitations.

## Resolving credentials between turns

For a worker that rechecks credentials on each turn, own one
`Transport::default()` per private account session. Use
`transport.endpoint(alias, approved_root, current_key)` in place of
`Endpoint::new`. Reapply the preset and any verified account or device ID.
Changing the alias or full root replaces the HTTP client. The transport
keeps no API key and sets no default authorization header. Drop the
transport and its endpoints when changing accounts or trust settings.

The client reuses the platform trust store for HTTPS. Default plain HTTP
clients accept loopback only, pin `localhost` to loopback and skip loading
TLS roots. Redirects and implicit retries stay disabled. Injected client
builders and WebSocket connections stay separate.

An endpoint and its clones reuse the last converted Chat or Responses
tool set only when all active definitions, their order, the wire format
and strictness match. The cache bounds retained nodes and string bytes.
Provider-specific edits apply to a private copy per request. Tool schemas
may contain private data, so keep the transport scoped to the worker.

## Private history

Keep the typed `Vec<ChatMessage>` returned by the runner in private storage.
For a direct completion, use `ChatMessage::from(&response)`. Wire JSON and
UI transcripts omit information needed for tool follow-ups. Tool metadata
can contain signed thinking, opaque data and a destination fingerprint.
Exclude it from tool dispatch, logs and UI events.

Native tools carry a scope derived from the approved API root, instance
alias, model, preset, protocol, adapter and any Codex account or Kimi device
identifier. A mismatched scope fails before connection. Access tokens can
rotate, so the host must isolate accounts and grants even when URLs match.
Give each account its own instance. `LlmProvider::history_scope` helps
distinguish destinations with identical public names. It cannot authorize
transfers or authenticate imported history.

Before a host-managed switch obtain consent for the remaining conversation,
including images and tool results. Clear session affinity and apply
`moonkit_harness::portable_history` to a copy. Legacy imports, manually
constructed calls and plain assistant reasoning have no scope marker.
The host owns their provenance. No transport remembers history globally.

## Optional SDK adapters

Each SDK feature enables `http`. Both adapters implement
`moonkit_llm::LlmProvider` and require an explicit nonempty API key, an
approved versioned root URL and a Tokio runtime. HTTPS and loopback HTTP are
accepted. Redirects are disabled. Construct a new provider when credentials,
destination or account change. Never share an instance across accounts.

Enable `provider-genai` to select a GenAI wire adapter explicitly.

```rust
use moonkit_llm::InputTokenAccounting;
use moonkit_providers::{Endpoint, GenaiAdapter, GenaiProvider};

fn model(root: &str, key: &str) -> Result<GenaiProvider, Box<dyn std::error::Error>> {
    let endpoint = Endpoint::new("research", root, Some(key))?;
    Ok(GenaiProvider::new(
        &endpoint,
        "local-chat",
        GenaiAdapter::OpenAI,
        InputTokenAccounting::Inclusive,
    )?)
}
```

GenAI uses the endpoint's HTTP client. Pass a plain API-key endpoint and the
native root for the selected wire adapter. For example, use the Anthropic
`/v1` root for `GenaiAdapter::Anthropic`. The SDK model mapper, auth resolver
and service target resolver pin the adapter, key and root for SDK calls.
The same endpoint and explicit key are used for Moonkit-framed streams.
Model IDs containing SDK namespaces or relative path segments are rejected.
GenAI 0.5 redirects its Zai adapter to a hard-coded service, so use
`GenaiAdapter::OpenAI` with the approved Zai compatibility root.

Choose accounting for the SDK's **reported** input tokens. Inclusive totals
include cache hits and cache writes. GenAI normalizes Anthropic completion
usage to inclusive totals. Anthropic streaming reports fresh input and cache
buckets separately. Moonkit reads those wire counters directly.

For GenAI Chat Completions and Anthropic streams, Moonkit builds the SDK's
typed input and sends the supported text and image subset with its own
bounded SSE reader. This preserves split UTF-8, CRLF, finishing deltas and
HTTP rejection status. It also avoids the SDK's unbounded partial-record
buffer. Model suffixes, Fireworks defaults, Anthropic budgets and xAI
reasoning accounting follow GenAI 0.5. Sender names and thought signatures
are unavailable through the SDK path.

GenAI's native Gemini and Cohere protocols still use its own framing.
Their partial buffers, split UTF-8 handling and event limits depend on the
SDK. GenAI 0.5 does not support streaming with `OpenAIResp`. Use native
Moonkit Responses for SSE and WebSockets.

Enable `provider-async-openai` for OpenAI Chat Completions.

```rust
use moonkit_providers::{AsyncOpenAiProvider, Result};

fn model(root: &str, key: &str) -> Result<AsyncOpenAiProvider> {
    AsyncOpenAiProvider::new("research", root, key, "local-chat")
}
```

The async-openai adapter enables only the SDK's `chat-completion-types`
feature for both completion and streaming. Moonkit sends both through
the same direct HTTP client with an explicit API key and URL. This keeps
status codes and retry headers intact. The SDK's convenience completion
method discards that distinction and can retry internally. Use native HTTP
for custom proxy, DNS or trust policy.

Streaming uses the SDK request and chunk types over Moonkit's pull-based SSE
reader. In async-openai 0.32 the convenience reader runs an unbounded
background task, can reconnect a POST, and loses the distinction between EOF
and `[DONE]`. Moonkit cancels by dropping the response and rejects premature
EOF. Chunks require the SDK's standard OpenAI fields including ID, object,
model, creation time and choice index. Both paths preserve string
`reasoning_content` and `reasoning` extensions and account for reported
prompt cache reads and writes.

Both adapters accept text and inline image inputs where supported by the
selected model. They reject native tool requests and tool history. Use
`Endpoint::model` for native tools, Responses WebSockets, provider-specific
policy overrides and explicit low-cost probes. SDK providers inherit the
trait's streaming probe, which can consume paid tokens. Limit tests to
authorized endpoints and wrap probes in the host timeout.

## Offline verification

Run the loopback tests with `cargo test --locked --offline -p moonkit-providers
--all-features --test http -- sdk::`. The fixtures gate further output on
receipt of the first delta and use synthetic tokens. Replace `sdk::` with
`continuity::` to exercise the native runner, including a tool follow-up,
a private checkpoint and a separate loopback destination. Use `flow::` for
HTTP chunk fragmentation, cancellation and stalled sockets, and `websocket::`
for fragmented Responses frames, pooling, expiry and interrupted tools.
