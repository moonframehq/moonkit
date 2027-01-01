//! Collect background completions from stream-only Codex and Copilot enterprise.
use {
    futures_util::StreamExt,
    moonkit_llm::{
        CompletionResponse, Error, EventStream, Result, StreamEvent, ToolCall,
        decode_tool_call_arguments_from_str,
    },
    serde_json::Value,
    std::collections::BTreeMap,
};

pub(super) async fn completion(
    mut stream: EventStream<'_>,
    tools: &[Value],
) -> Result<CompletionResponse> {
    let mut response = CompletionResponse::default();
    let mut calls = BTreeMap::new();
    // Stream-only completions bypass transport::json and its body bound.
    // Apply the same retained text budget across all fragments.
    let mut remaining = 16_usize * 1024 * 1024;
    let mut append = |field: &mut Option<String>, text: &str| -> Result<()> {
        remaining = remaining
            .checked_sub(text.len())
            .ok_or_else(|| Error::Protocol("completion too large".into()))?;
        field.get_or_insert_default().push_str(text);
        Ok(())
    };
    while let Some(event) = stream.next().await {
        match event {
            StreamEvent::Delta(text) => append(&mut response.text, &text)?,
            StreamEvent::ReasoningDelta(text) => append(&mut response.reasoning, &text)?,
            StreamEvent::ToolCallStart {
                id,
                name,
                index,
                metadata,
            } => {
                calls.insert(index, (id, name, metadata, String::new()));
            },
            StreamEvent::ToolCallArgumentsDelta { index, delta } => {
                let (_, _, _, args) = calls.get_mut(&index).ok_or(Error::DeliveryUnknown)?;
                args.push_str(&delta);
            },
            StreamEvent::ToolCallComplete { .. } | StreamEvent::ProviderRaw(_) => {},
            StreamEvent::Error(error) => return Err(error),
            StreamEvent::Done(usage) => {
                response.usage = usage;
                response.tool_calls = calls
                    .into_values()
                    .map(|(id, name, metadata, args)| {
                        let decoded = decode_tool_call_arguments_from_str(&args);
                        ToolCall {
                            id,
                            name,
                            metadata,
                            arguments: decoded.arguments,
                            argument_diagnostic: decoded.diagnostic,
                        }
                    })
                    .collect();
                crate::openai_compat::normalize_tool_call_arguments_from_schemas(
                    &mut response.tool_calls,
                    tools,
                );
                return Ok(response);
            },
        }
    }
    Err(Error::DeliveryUnknown)
}
