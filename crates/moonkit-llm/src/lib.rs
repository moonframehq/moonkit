//! Runtime-independent model contracts extracted from Moltis.
//!
//! Implement [LlmProvider] for each concrete model. The host supplies network
//! access, credentials, timeouts, cancellation and persistence. Streams are
//! polled by the caller. There are no optional features.
//!
//! Use [HistoryOptions] for stored sessions and [provider_values_to_chat_messages]
//! for provider-bound payloads. [ChatMessage::to_openai_value] constructs wire
//! input. Keep the typed message for private history to retain reasoning.
//!
//! Adapted from Moltis agents and config at `81e2eba2`. See LICENSE.md.

// keep-sorted start
mod arguments;
mod chat;
mod chat_config;
mod convert;
mod error;
mod json_repair;
mod normalize;
mod options;
mod providers;
mod stream;
mod tool_result;
mod types;
// keep-sorted end

pub use {
    arguments::{
        DecodedToolCallArguments, decode_tool_call_arguments, decode_tool_call_arguments_from_str,
        decode_tool_call_arguments_with_diagnostic,
    },
    chat::{ChatMessage, ContentPart, UserContent},
    chat_config::{
        AuxiliaryModelsConfig, ChatConfig, CompactionConfig, CompactionMode, MessageQueueMode,
        PromptMemoryMode, ToolRegistryMode,
    },
    convert::{
        HistoryOptions, extract_tool_call_metadata, provider_values_to_chat_messages,
        values_to_chat_messages, values_to_chat_messages_with_tool_result_limit,
    },
    error::{Error, Result},
    json_repair::repair_json,
    normalize::normalize_tool_call_arguments_from_schemas,
    options::{AgentModelConfig, AgentToolControls, ReasoningEffort, ToolChoice},
    providers::{
        CacheRetention, ModelOverride, OAuthProviderConfig, ProviderEntry, ProviderStreamTransport,
        ProvidersConfig, ToolMode, ToolPolicyConfig, WireApi,
    },
    stream::{
        EventStream, LlmProvider, ProviderAttemptEvent, ProviderIdentity, StreamEvent,
        TrackedEventStream, TrackedStreamEvent,
    },
    tool_result::sanitize_tool_result,
    types::{
        CompletionResponse, InputTokenAccounting, MAX_CAPTURED_PROVIDER_RAW_EVENTS, ModelMetadata,
        TOOL_CALL_METADATA_KEYS, ToolCall, ToolCallArgumentDiagnostic, ToolCallArgumentSource,
        Usage, push_capped_provider_raw_event,
    },
};
