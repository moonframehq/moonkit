//! Moltis's model and tool loop, with effects supplied by the application.
//!
//! Pass an ordered conversation (including the current prompt) to [Turn::new]
//! and await [run]. [Host] owns permissions, timers, cancellation, and tools.
//! The runner has no optional features and starts no tasks.
//!
//! # Host responsibilities
//!
//! Supply a concrete model instance for each destination, including an
//! instance-specific provider name. Allocate [CircuitBreakers] per profile
//! and credential revision. Include only preauthorized [Turn::fallbacks].
//! Initial history belongs to [Turn::provider]. Call [portable_history] when
//! transferring a transcript to another destination outside this runner.
//! Only the host can authorize sharing the remaining content, including
//! tool results and images. Nested routing clients own the same checks.
//! Tool schemas are an allowlist. [Host::approve] must authorize the exact
//! normalized arguments, including repaired JSON and explicit `/sh` calls.
//! Execution, sandbox enforcement and credentials remain with the host.
//! Treat tool results and child answers as untrusted data.
//!
//! Append [RunnerEvent::TextDelta] to the current iteration and keep
//! [RunnerEvent::ThinkingText] separate. Progress and final events are
//! snapshots. [Delivery::Complete] produces no simulated stream. Save
//! [AgentRunResult::messages] privately, including provider metadata.
//!
//! # Lazy tools
//!
//! [run] keeps the full registry by default. Use [run_lazy] with a
//! [ToolCatalog] and an explicit [ToolAudience] to start with only
//! `tool_search`. `turn.controls.active_tools` narrows the catalog before
//! discovery. Leave [Turn::tools] empty. Only names and descriptions appear
//! in searches. Register only content approved for all destinations.
//!
//! [Host::approve] gates each search, activation and actual tool call.
//! [Host::approve_activation] can additionally deny disclosure of the schema
//! using private source metadata. Blocking or replacing an activation's
//! persistence envelope prevents installation. Activation never carries
//! over to a new turn. Children inherit only a filtered snapshot of visible
//! tools and cannot search the parent catalog.
//!
//! # Streaming
//!
//! [Host::stream_delta] forwards to [Host::event] by default. Adjacent ready
//! fragments can share a delta. The first fragment and any queued text when
//! the source stalls are delivered without a timer. Each streamed response
//! accepts up to 16 MiB of text and reasoning, 8 MiB of native tool argument bytes,
//! 8 MiB of tool names, IDs and metadata, and 1024 tool calls. Exceeding a
//! limit interrupts the response before any of its tools run.
//! Separately, a batch can stage up to 16 MiB of tool results, including
//! images and nested values. Overflow interrupts the turn before persistence.
//! Tools may already have run, so callers must not replay the batch.
//!
//! # Retry policy
//!
//! Only a confirmed unsent request or an explicit rate-limit rejection can
//! trigger a same-provider retry. An approved fallback also requires a
//! definitive rejection or non-delivery. See [Error::allows_fallback].
//! Server waits apply across shared [CircuitBreakers]. With no other eligible
//! destination, waits longer than sixty seconds return a rate-limit error.
//! Timeouts, generic server failures and premature EOF can follow a billable
//! request. These return [Error::Interrupted] even before the first token.
//! Providers must enforce the same rule inside their own clients and report
//! [moonkit_llm::Error::NotSent] only when non-delivery is certain.
//!
//! # Foreground delegation
//!
//! Add [spawn_agent_schema] and opt in with [Host::delegation]. Each approved
//! child runs inside its parent's tool future with a fresh conversation. Its
//! tool scope is the intersection of visible schemas, [Delegation::allowed_tools]
//! and the request filters. All tools still need approval. Only an explicit
//! [Host::child_provider] can change destinations. Child calls reserve the
//! `moonkit-child-` ID prefix in host callbacks. Provider IDs stay intact
//! on the wire. Child usage contributes to the turn total. Child events go
//! through [Host::child_event] and each started child has one end event even
//! if its parent is dropped. Detached jobs and session stores belong to apps.
//!
//! # Private compaction
//!
//! [Host::before_compaction] gates context recovery. Providing a scoped
//! [Host::memory_writer] also authorizes one silent, append-only memory pass
//! on the active provider before compaction. It uses no workspace tools.
//! [Host::summary_provider] can select a separately authorized model for
//! LLM-backed summaries. Its copy omits images and provider-private metadata.
//! The host must authorize sharing the remaining text and tool contents.
//!
//! Derived from Moltis `crates/{agents,chat,tools}/src` at 81e2eba2.
//! See MOLTIS-LICENSE.md and the deterministic compaction attribution.

// keep-sorted start
mod api;
mod catalog;
mod chain;
mod child;
mod compact;
mod context;
mod cooldown;
mod deltas;
mod deterministic;
mod error;
mod helpers;
mod history;
mod memory;
mod registry;
mod response_sanitizer;
mod runner;
mod streaming;
mod tool_arg_validator;
mod tool_loop_detector;
mod tool_parsing;
mod tools;
// keep-sorted end

pub use {
    api::*,
    catalog::{ToolAudience, ToolCatalog, ToolSource},
    child::{Delegation, SubAgentOutcome, spawn_agent_schema},
    cooldown::CircuitBreakers,
    error::{Error, Result},
    helpers::explicit_shell_command,
    history::portable_history,
    memory::{MemoryFile, MemoryWriter},
    runner::{run, run_lazy},
};
