//! Shared rules for the optional SDK paths extracted from Moltis.
use {
    crate::{
        http::{sse::Records, transport},
        openai_compat::UsageSnapshot,
    },
    moonkit_llm::{ChatMessage, Error, EventStream, Result, StreamEvent, Usage},
    serde_json::Value,
};

#[cfg(feature = "provider-async-openai")]
pub(crate) mod async_openai;
#[cfg(feature = "provider-genai")]
pub(crate) mod genai;

// GenAI traces raw provider bodies on some failures. Suppress those
// diagnostics only while polling their futures, including stream reads.
#[cfg(feature = "provider-genai")]
async fn private<T>(future: impl Future<Output = T>) -> T {
    use tracing::instrument::WithSubscriber;
    future.with_subscriber(tracing::Dispatch::none()).await
}

fn validate(provider: &str, messages: &[ChatMessage], tools: &[Value]) -> Result<()> {
    if !tools.is_empty()
        || messages.iter().any(|message| match message {
            ChatMessage::Assistant { tool_calls, .. } => !tool_calls.is_empty(),
            ChatMessage::Tool { .. } => true,
            ChatMessage::System { .. } | ChatMessage::User { .. } => false,
        })
    {
        return Err(Error::UnsupportedTools {
            provider: provider.to_owned(),
        });
    }
    Ok(())
}

// SDK convenience readers can reconnect a POST or interpret HTTP chunks as
// UTF-8 boundaries. Both Chat adapters keep the same pull-based SSE reader.
fn chat_stream<'a>(
    request: impl FnOnce() -> Result<reqwest::RequestBuilder> + Send + 'a,
    mut decode: impl FnMut(&str, &mut UsageSnapshot) -> Result<Vec<StreamEvent>> + Send + 'a,
    usage: impl FnOnce(&UsageSnapshot) -> Usage + Send + 'a,
) -> EventStream<'a> {
    transport::events(async_stream::try_stream! {
        let req = request()?.header("accept", "text/event-stream");
        let mut response = transport::inference(req).await?;
        let mut records: Records = Default::default();
        let mut tokens = UsageSnapshot::default();
        let mut visible = false;
        while let Some(chunk) = response.chunk().await.map_err(|_| Error::DeliveryUnknown)? {
            let mut rest = chunk.as_ref();
            while let Some((_, data)) = records.next(&mut rest).map_err(transport::after_acceptance)? {
                if data.trim().is_empty() { continue; }
                if data.trim() == "[DONE]" {
                    if !visible { Err(Error::DeliveryUnknown)?; }
                    yield StreamEvent::Done(usage(&tokens));
                    return;
                }
                for event in decode(&data, &mut tokens).map_err(transport::after_acceptance)? {
                    visible |= matches!(event, StreamEvent::Delta(_));
                    yield event;
                }
            }
        }
        Err(Error::DeliveryUnknown)?;
    })
}
