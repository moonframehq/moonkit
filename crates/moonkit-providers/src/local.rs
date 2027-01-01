//! Local model registry, prompt serialization, grammar and output parsing.
//! Hardware, file storage and execution belong to the host inference service.

// keep-sorted start
mod chat_template_sanitize;
mod chat_templates;
mod models;
mod response_parser;
mod tool_grammar;
// keep-sorted end
pub use {
    chat_template_sanitize::{
        ChatTemplateStreamFilter, sanitize_template_content, strip_chat_template_tokens,
        strip_chat_template_tokens_checked,
    },
    chat_templates::{ChatTemplateHint, format_messages},
    models::{LocalModelDef, MLX_MODELS, MODEL_REGISTRY, MlxModelDef, find_model},
    response_parser::{
        JsonResponseParser, MlxCliResponseParser, ParsedResponse, PassthroughParser, ResponseParser,
    },
    tool_grammar::build_tool_call_grammar,
};
