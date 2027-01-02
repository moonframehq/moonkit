//! Pull the next SSE record only when the caller polls. Dropping this stream
//! drops the response, including while the server is withholding the next byte.
use std::collections::{BTreeMap, BTreeSet};

use {
    futures_util::stream::BoxStream,
    moonkit_llm::{Error, Result, StreamEvent},
    reqwest::Response,
    serde_json::Value,
};

use {
    super::{Protocol, transport},
    crate::openai_compat::{self as compat, SseLineResult, StreamingToolState},
};

mod responses;
mod thinking;
use responses::ResponsesStreamState;

/// Both image and text Responses may omit a terminal snapshot. When present,
/// its status and output must agree with the completion event.
pub(super) fn validate_completed(response: &Value) -> Result<()> {
    if !response.is_object()
        || !response["error"].is_null()
        || !response["incomplete_details"].is_null()
        || (!response["status"].is_null() && response["status"] != "completed")
        || response.get("output").is_some_and(|v| !v.is_array())
    {
        return Err(Error::Protocol("invalid Responses completion".into()));
    }
    Ok(())
}

pub(super) const MAX_EVENT_BYTES: usize = 8 * 1024 * 1024;

#[derive(Default)]
pub(super) struct Records<const LIMIT: usize = MAX_EVENT_BYTES> {
    line: Vec<u8>,
    data: String,
    after_cr: bool,
    started: bool,
    has_data: bool,
    error_event: bool,
    event: Option<&'static str>,
}

impl<const LIMIT: usize> Records<LIMIT> {
    // A transport chunk can end inside a UTF-8 scalar, a CRLF or a JSON
    // token. Decode only whole lines and join data fields before parsing.
    #[inline]
    pub(super) fn next(
        &mut self,
        chunk: &mut &[u8],
    ) -> Result<Option<(Option<&'static str>, String)>> {
        while !chunk.is_empty() {
            if std::mem::take(&mut self.after_cr)
                && let Some(rest) = chunk.strip_prefix(b"\n")
            {
                *chunk = rest;
                continue;
            }
            // Check the bound before growing the buffer, including bytes
            // already accumulated across chunks and earlier data fields.
            let end = chunk
                .iter()
                .position(|&b| matches!(b, b'\r' | b'\n'))
                .unwrap_or(chunk.len());
            if end > LIMIT - self.line.len() - self.data.len() {
                return Err(Error::Protocol("SSE event too large".into()));
            }
            match &chunk[..end] {
                [byte] => self.line.push(*byte),
                bytes => self.line.extend_from_slice(bytes),
            }
            let Some((&delimiter, rest)) = chunk[end..].split_first() else {
                *chunk = &[];
                return Ok(None);
            };
            *chunk = rest;
            self.after_cr = delimiter == b'\r';
            if let Some(record) = self.finish_line()? {
                return Ok(Some(record));
            }
        }
        Ok(None)
    }

    fn finish_line(&mut self) -> Result<Option<(Option<&'static str>, String)>> {
        if !std::mem::replace(&mut self.started, true) && self.line.starts_with(b"\xef\xbb\xbf") {
            self.line.drain(..3);
        }
        if self.line.is_empty() {
            self.has_data = false;
            if std::mem::take(&mut self.error_event) {
                let error = serde_json::from_str(&self.data)
                    .ok()
                    .as_ref()
                    .and_then(transport::interrupted);
                return Err(
                    error.unwrap_or_else(|| Error::Protocol("provider stream failed".into()))
                );
            }
            let name = self.event.take();
            return Ok((!self.data.is_empty()).then(|| (name, std::mem::take(&mut self.data))));
        }
        let line =
            std::str::from_utf8(&self.line).map_err(|_| Error::Protocol("invalid UTF-8".into()))?;
        if let Some(event) = line.strip_prefix("event:") {
            self.event = [
                "message_start",
                "message_delta",
                "message_stop",
                "content_block_start",
                "content_block_delta",
                "content_block_stop",
                "ping",
                "response.output_text.delta",
                "response.output_text.done",
                "response.reasoning_summary_text.delta",
                "response.reasoning_summary_text.done",
                "response.reasoning_text.delta",
                "response.reasoning_text.done",
                "response.output_item.added",
                "response.output_item.done",
                "response.function_call_arguments.delta",
                "response.function_call_arguments.done",
                "response.completed",
            ]
            .into_iter()
            .find(|&name| name == event.trim());
            self.error_event |= matches!(
                event.trim(),
                "error" | "response.failed" | "response.incomplete" | "response.cancelled"
            );
        }
        if let Some(data) = line
            .strip_prefix("data:")
            .or_else(|| (line == "data").then_some(""))
        {
            if std::mem::replace(&mut self.has_data, true) {
                self.data.push('\n')
            }
            self.data.push_str(data.strip_prefix(' ').unwrap_or(data));
        }
        self.line.clear();
        Ok(None)
    }
}

enum Decoder {
    Chat(StreamingToolState),
    Responses(ResponsesStreamState),
    Anthropic(AnthropicStream),
}

impl Decoder {
    fn new(protocol: Protocol) -> Self {
        match protocol {
            Protocol::ChatCompletions => Self::Chat(Default::default()),
            Protocol::Responses => Self::Responses(Default::default()),
            Protocol::Anthropic => Self::Anthropic(Default::default()),
        }
    }

    fn decode(
        &mut self,
        data: &str,
        pending: &BTreeMap<usize, String>,
        name: Option<&str>,
    ) -> Result<Vec<StreamEvent>> {
        match self {
            Self::Chat(state) => match compat::process_openai_sse_line(data, state) {
                SseLineResult::Skip => Err(Error::Protocol("invalid SSE JSON".into())),
                SseLineResult::Events(events) => Ok(events),
                SseLineResult::Done => Ok(compat::finalize_stream(state)),
            },
            Self::Responses(state) => state.decode(data, pending, name),
            Self::Anthropic(state) => state.decode(data, name),
        }
    }
}

#[derive(Default)]
struct AnthropicStream {
    thinking: thinking::Thinking,
    usage: compat::UsageSnapshot,
    tools: BTreeSet<usize>,
    saw_tool: bool,
    empty_inputs: BTreeSet<usize>,
}

impl AnthropicStream {
    fn decode(&mut self, data: &str, name: Option<&str>) -> Result<Vec<StreamEvent>> {
        let mut evt: Value =
            serde_json::from_str(data).map_err(|_| Error::Protocol("invalid SSE JSON".into()))?;
        let invalid = || Error::Protocol("invalid Anthropic event".into());
        // GenAI-compatible streams can carry the event name only in SSE.
        // Fill absent types, never overwrite a conflicting body discriminator.
        if let Some(name) = name {
            if !evt.is_object() || (!evt["type"].is_null() && evt["type"] != name) {
                return Err(invalid());
            }
            if evt["type"].is_null() {
                evt["type"] = Value::String(name.into());
            }
            if name == "content_block_delta" && evt["delta"]["type"].is_null() {
                let delta = &evt["delta"];
                let mut fields = [
                    ("text", "text_delta"),
                    ("thinking", "thinking_delta"),
                    ("signature", "signature_delta"),
                    ("partial_json", "input_json_delta"),
                ]
                .into_iter()
                .filter(|(key, _)| !delta[*key].is_null());
                let (key, kind) = fields.next().ok_or_else(invalid)?;
                if !delta[key].is_string() || fields.next().is_some() {
                    return Err(invalid());
                }
                evt["delta"]["type"] = Value::String(kind.into());
            }
        }
        let index = evt["index"].as_u64().unwrap_or_default() as usize;
        let delta = &evt["delta"];
        let block = &evt["content_block"];
        if !evt["error"].is_null() || evt["type"] == "error" {
            return Err(transport::remote_error(&evt)
                .unwrap_or_else(|| Error::Protocol("message failed".into())));
        }
        if !evt["type"].is_string() || evt.get("index").is_some_and(|v| !v.is_u64()) {
            return Err(invalid());
        }
        self.thinking.observe(&evt, index)?;
        let event = match evt["type"].as_str() {
            Some("message_start") => {
                self.usage.update(&evt["message"]);
                return Ok(vec![]);
            },
            Some("message_delta") => {
                super::anthropic::check_stop(delta)?;
                if delta["stop_reason"] == "tool_use" && !self.saw_tool {
                    return Err(invalid());
                }
                self.usage.update(&evt);
                return Ok(vec![]);
            },
            Some("content_block_start") if block["type"] == "tool_use" => {
                self.saw_tool = true;
                self.tools.insert(index);
                let mut events = vec![StreamEvent::ToolCallStart {
                    index,
                    id: block["id"].as_str().unwrap_or_default().into(),
                    name: block["name"].as_str().unwrap_or_default().into(),
                    metadata: self.thinking.blocks.take(),
                }];
                if let Some(input) = block.get("input").filter(|v| !v.is_null()) {
                    let object = input
                        .as_object()
                        .ok_or_else(|| Error::Protocol("invalid tool input".into()))?;
                    if object.is_empty() {
                        self.empty_inputs.insert(index);
                    } else {
                        events.push(StreamEvent::ToolCallArgumentsDelta {
                            index,
                            delta: input.to_string(),
                        });
                    }
                }
                return Ok(events);
            },
            Some("content_block_start") if block["type"] == "text" => {
                let Some(text) = block["text"].as_str().filter(|s| !s.is_empty()) else {
                    return Ok(vec![]);
                };
                StreamEvent::Delta(text.into())
            },
            Some("content_block_start") if block["type"] == "thinking" => {
                let Some(text) = block["thinking"].as_str().filter(|s| !s.is_empty()) else {
                    return Ok(vec![]);
                };
                StreamEvent::ReasoningDelta(text.into())
            },
            Some("content_block_delta") => match delta["type"].as_str() {
                Some("text_delta") => {
                    StreamEvent::Delta(delta["text"].as_str().ok_or_else(invalid)?.into())
                },
                Some("thinking_delta") => StreamEvent::ReasoningDelta(
                    delta["thinking"].as_str().ok_or_else(invalid)?.into(),
                ),
                Some("input_json_delta") => {
                    let partial = delta["partial_json"].as_str().ok_or_else(invalid)?;
                    if partial.is_empty() {
                        return Ok(vec![]);
                    };
                    self.empty_inputs.remove(&index);
                    StreamEvent::ToolCallArgumentsDelta {
                        index,
                        delta: partial.into(),
                    }
                },
                None => return Err(invalid()),
                Some(_) => return Ok(vec![]),
            },
            Some("content_block_stop") if self.tools.remove(&index) => {
                let end = StreamEvent::ToolCallComplete { index };
                if self.empty_inputs.remove(&index) {
                    return Ok(vec![
                        StreamEvent::ToolCallArgumentsDelta {
                            index,
                            delta: "{}".into(),
                        },
                        end,
                    ]);
                }
                end
            },
            Some("message_stop") => {
                super::anthropic::check_stop(&evt)?;
                if evt["stop_reason"] == "tool_use" && !self.saw_tool {
                    return Err(invalid());
                }
                self.usage.update(&evt);
                StreamEvent::Done(self.usage.finish())
            },
            _ => return Ok(vec![]),
        };
        Ok(vec![event])
    }
}

/// Both network transports enforce the same completion and tool invariants.
pub(super) struct StreamState {
    decoder: Decoder,
    output: bool,
    pending: BTreeMap<usize, String>,
    argument_bytes: usize,
    identity_bytes: usize,
    ids: BTreeSet<String>,
    ready: BTreeSet<usize>,
}

impl StreamState {
    pub(super) fn new(protocol: Protocol) -> Self {
        Self {
            decoder: Decoder::new(protocol),
            output: false,
            pending: BTreeMap::new(),
            argument_bytes: 0,
            identity_bytes: 0,
            ids: BTreeSet::new(),
            ready: BTreeSet::new(),
        }
    }

    pub(super) fn decode(&mut self, data: &str, name: Option<&str>) -> Result<Vec<StreamEvent>> {
        let mut events = self.decoder.decode(data, &self.pending, name)?;
        for event in &events {
            match event {
                StreamEvent::Error(error) => return Err(error.clone()),
                StreamEvent::ToolCallStart {
                    index,
                    id,
                    name,
                    metadata,
                } => {
                    // Signed Messages and encrypted Responses blocks have a
                    // separate aggregate bound in replay::Blocks.
                    let signature = metadata
                        .as_ref()
                        .and_then(|m| m.get("thought_signature"))
                        .and_then(Value::as_str);
                    self.identity_bytes = self
                        .identity_bytes
                        .saturating_add(id.len())
                        .saturating_add(name.len())
                        .saturating_add(signature.map_or(0, str::len));
                    if self.identity_bytes > MAX_EVENT_BYTES
                        || id.trim().is_empty()
                        || name.trim().is_empty()
                        || self.ids.len() >= 1024
                        || !self.ids.insert(id.clone())
                        || self.ready.contains(index)
                        || self.pending.insert(*index, String::new()).is_some()
                    {
                        return Err(Error::Protocol("invalid tool start".into()));
                    }
                },
                StreamEvent::ToolCallArgumentsDelta { index, delta } => {
                    let args = self
                        .pending
                        .get_mut(index)
                        .ok_or_else(|| Error::Protocol("orphan tool fragment".into()))?;
                    if delta.len() > MAX_EVENT_BYTES - self.argument_bytes {
                        return Err(Error::Protocol("tool arguments too large".into()));
                    }
                    args.push_str(delta);
                    self.argument_bytes += delta.len();
                },
                StreamEvent::ToolCallComplete { index } => {
                    let args = self
                        .pending
                        .remove(index)
                        .ok_or_else(|| Error::Protocol("orphan tool end".into()))?;
                    // Completed calls are still held by the consumer until Done.
                    // Count their arguments against the same turn budget.
                    if args.is_empty() {
                        return Err(Error::UnexpectedEof);
                    }
                    match serde_json::from_str::<Value>(&args) {
                        Ok(Value::Object(_)) => {},
                        Err(error) if error.is_eof() => return Err(Error::UnexpectedEof),
                        _ => return Err(Error::Protocol("invalid tool arguments".into())),
                    }
                    self.ready.insert(*index);
                    self.output = true;
                },
                StreamEvent::Delta(text) => self.output |= !text.is_empty(),
                StreamEvent::Done(_) => {
                    if !self.pending.is_empty() {
                        return Err(Error::UnexpectedEof);
                    }
                    if !self.output {
                        return Err(Error::EmptyStream);
                    }
                },
                StreamEvent::ReasoningDelta(_) | StreamEvent::ProviderRaw(_) => {},
            }
        }
        // A block stop is provisional. In particular, Anthropic may report
        // max_tokens after the final tool block. Release completions only
        // when the entire turn is known to be successful.
        if !self.ready.is_empty() {
            events.retain(|e| !matches!(e, StreamEvent::ToolCallComplete { .. }));
            if matches!(events.last(), Some(StreamEvent::Done(_)))
                && let Some(done) = events.pop()
            {
                events.extend(
                    std::mem::take(&mut self.ready)
                        .into_iter()
                        .map(|index| StreamEvent::ToolCallComplete { index }),
                );
                events.push(done);
            }
        }
        Ok(events)
    }
}

pub(super) fn events(
    protocol: Protocol,
    mut response: Response,
) -> BoxStream<'static, Result<StreamEvent>> {
    Box::pin(async_stream::try_stream! {
        let mut records = Records::<MAX_EVENT_BYTES>::default();
        let mut state = StreamState::new(protocol);
        while let Some(chunk) = response.chunk().await.map_err(transport::network)? {
            let mut rest = chunk.as_ref();
            while let Some((name, data)) = records.next(&mut rest)? {
                if data.trim().is_empty() { continue }
                for event in state.decode(data.trim(),name)? {
                    if matches!(event, StreamEvent::Done(_)) {
                        yield event;
                        return;
                    }
                    yield event;
                }
            }
        }
        Err(Error::UnexpectedEof)?;
    })
}

#[cfg(test)]
mod tests;
