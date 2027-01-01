//! Responses sends incremental items, final item snapshots, or both. Keep
//! tool identities until response.completed so a snapshot can supply a missing
//! suffix without repeating prior arguments or accepting a contradictory call.
use {
    super::{compat, transport},
    moonkit_llm::{Error, Result, StreamEvent},
    serde_json::Value,
    sha2::{Digest, Sha256},
    std::collections::{BTreeMap, BTreeSet},
};

struct Call {
    id: String,
    name: String,
    item_id: Option<String>,
}

#[derive(Default)]
pub(super) struct ResponsesStreamState {
    calls: BTreeMap<usize, Call>,
    item_id_bytes: usize,
    blocks: super::super::replay::Blocks,
    encrypted: BTreeMap<usize, [u8; 32]>,
    visible: Transcript,
    reasoning: Transcript,
    summary: Transcript,
    usage: compat::UsageSnapshot,
}

type Arguments = BTreeMap<usize, String>;

fn protocol() -> Error {
    Error::Protocol("inconsistent Responses item".into())
}

/// A final item may contain a suffix absent from the live deltas. Reject
/// contradictions before releasing any tool calls to the runner.
#[derive(Default)]
struct Transcript {
    sent: BTreeMap<(usize, usize), String>,
    bytes: usize,
}

enum Fragment<'a> {
    Delta(&'a Value),
    Snapshot(&'a Value),
}

impl Transcript {
    fn append(
        &mut self,
        index: usize,
        part: usize,
        fragment: Fragment<'_>,
    ) -> Result<Option<String>> {
        let key = (index, part);
        let previous = self.sent.get(&key).map_or("", String::as_str);
        let text = match fragment {
            Fragment::Delta(value) => value.as_str().ok_or_else(protocol)?,
            Fragment::Snapshot(value) => value
                .as_str()
                .and_then(|text| text.strip_prefix(previous))
                .ok_or_else(protocol)?,
        };
        if text.is_empty() {
            return Ok(None);
        }
        if text.len() > super::MAX_EVENT_BYTES - self.bytes
            || (self.sent.len() >= 4096 && !self.sent.contains_key(&key))
        {
            return Err(protocol());
        }
        self.bytes += text.len();
        self.sent.entry(key).or_default().push_str(text);
        Ok(Some(text.into()))
    }
}

impl ResponsesStreamState {
    fn call_index(&self, event: &Value) -> Result<usize> {
        let explicit = compat::responses_output_index(event, usize::MAX);
        if explicit != usize::MAX {
            let call = self.calls.get(&explicit).ok_or_else(protocol)?;
            if let (Some(got), Some(expected)) =
                (event["item_id"].as_str(), call.item_id.as_deref())
                && got != expected
            {
                return Err(protocol());
            }
            return Ok(explicit);
        }
        if let Some(id) = event["item_id"].as_str() {
            return self
                .calls
                .iter()
                .find_map(|(&index, c)| (c.item_id.as_deref() == Some(id)).then_some(index))
                .ok_or_else(protocol);
        }
        if self.calls.len() != 1 {
            return Err(protocol());
        }
        self.calls.keys().next().copied().ok_or_else(protocol)
    }

    fn snapshot(
        index: usize,
        args: &Value,
        pending: &Arguments,
        events: &mut Vec<StreamEvent>,
    ) -> Result<()> {
        if args.is_null() {
            return Ok(());
        }
        let full = args.as_str().ok_or_else(protocol)?;
        if full.is_empty() {
            return Ok(());
        }
        let sent = pending.get(&index).map_or("", String::as_str);
        if let Some(rest) = full.strip_prefix(sent) {
            if !rest.is_empty() {
                events.push(StreamEvent::ToolCallArgumentsDelta {
                    index,
                    delta: rest.into(),
                });
            }
            return Ok(());
        }
        // Some services reformat whitespace or object keys in snapshots.
        if let (Ok(previous), Ok(finalized)) = (
            serde_json::from_str::<Value>(sent),
            serde_json::from_str::<Value>(full),
        ) && previous == finalized
        {
            return Ok(());
        }
        Err(protocol())
    }

    fn final_item(
        &mut self,
        index: usize,
        item: &Value,
        pending: &Arguments,
        events: &mut Vec<StreamEvent>,
    ) -> Result<Option<usize>> {
        // An opening function item may still be in progress. A final
        // snapshot must never endorse that state, even if its JSON parses.
        if item["type"] == "function_call"
            && !item["status"].is_null()
            && item["status"] != "completed"
        {
            return Err(protocol());
        }
        self.item(index, item, pending, events)
    }

    fn item(
        &mut self,
        index: usize,
        item: &Value,
        pending: &Arguments,
        events: &mut Vec<StreamEvent>,
    ) -> Result<Option<usize>> {
        if !item["type"].is_string()
            || (!item["content"].is_null()
                && item["type"] == "message"
                && !item["content"].is_array())
            || (!item["summary"].is_null()
                && item["type"] == "reasoning"
                && !item["summary"].is_array())
            || matches!(
                item["status"].as_str(),
                Some("failed" | "incomplete" | "cancelled")
            )
        {
            return Err(protocol());
        }
        if item["type"] != "function_call"
            && let Some(id) = item["id"].as_str()
            && self
                .calls
                .values()
                .any(|call| call.item_id.as_deref() == Some(id))
        {
            return Err(protocol());
        }
        match item["type"].as_str() {
            Some("function_call") => {
                if ["call_id", "id", "name"].iter().any(|key| {
                    item.get(*key)
                        .is_some_and(|v| v.as_str().is_none_or(|s| s.trim().is_empty()))
                }) {
                    return Err(protocol());
                }
                let id = item["call_id"].as_str();
                let name = item["name"].as_str();
                let item_id = item["id"].as_str();
                // A final output array can omit intermediate reasoning items,
                // changing positional indices. Call IDs survive that compaction.
                let index = self
                    .calls
                    .iter()
                    .find_map(|(&i, call)| {
                        (id == Some(call.id.as_str())
                            || (item_id.is_some() && call.item_id.as_deref() == item_id))
                            .then_some(i)
                    })
                    .unwrap_or(index);
                if let Some(call) = self.calls.get_mut(&index) {
                    if (id.is_none() && (item_id.is_none() || item_id != call.item_id.as_deref()))
                        || id.is_some_and(|got| call.id != got)
                        || name.is_some_and(|got| call.name != got)
                        || matches!((call.item_id.as_deref(),item_id),(Some(old),Some(new)) if old!=new)
                    {
                        return Err(protocol());
                    }
                    if call.item_id.is_none()
                        && let Some(item_id) = item_id
                    {
                        self.item_id_bytes = self.item_id_bytes.saturating_add(item_id.len());
                        if self.item_id_bytes > super::MAX_EVENT_BYTES {
                            return Err(protocol());
                        }
                        call.item_id = Some(item_id.into());
                    }
                } else {
                    let id = id.ok_or_else(protocol)?;
                    let name = name.ok_or_else(protocol)?;
                    self.item_id_bytes = self
                        .item_id_bytes
                        .saturating_add(item_id.map_or(0, str::len));
                    if self.calls.len() >= 1024 || self.item_id_bytes > super::MAX_EVENT_BYTES {
                        return Err(protocol());
                    }
                    self.calls.insert(index, Call {
                        id: id.into(),
                        name: name.into(),
                        item_id: item_id.map(str::to_owned),
                    });
                    events.push(StreamEvent::ToolCallStart {
                        id: id.into(),
                        name: name.into(),
                        index,
                        metadata: self.blocks.take(),
                    });
                }
                Self::snapshot(index, &item["arguments"], pending, events)?;
                return Ok(Some(index));
            },
            Some("message") => {
                if let Some(parts) = item["content"].as_array() {
                    for (part, value) in parts.iter().enumerate() {
                        if value["type"] == "output_text"
                            && let Some(text) = self.visible.append(
                                index,
                                part,
                                Fragment::Snapshot(&value["text"]),
                            )?
                        {
                            events.push(StreamEvent::Delta(text));
                        }
                    }
                }
            },
            Some("reasoning") => {
                if !item["encrypted_content"].is_null() {
                    let encrypted = item["encrypted_content"]
                        .as_str()
                        .filter(|s| !s.is_empty())
                        .ok_or_else(protocol)?;
                    let digest: [u8; 32] = Sha256::digest(encrypted).into();
                    if let Some(previous) = self.encrypted.get(&index) {
                        if *previous != digest {
                            return Err(protocol());
                        }
                    } else {
                        // Once a tool start was published its metadata cannot
                        // be amended. Never attach a late block to another call.
                        if self.calls.range(index..).next().is_some()
                            || self.encrypted.len() >= 1024
                        {
                            return Err(protocol());
                        }
                        self.encrypted.insert(index, digest);
                        self.blocks.push(super::Protocol::Responses, item)?;
                    }
                }
                if let Some(parts) = item["summary"].as_array() {
                    for (part, value) in parts.iter().enumerate() {
                        if let Some(text) =
                            self.summary
                                .append(index, part, Fragment::Snapshot(&value["text"]))?
                        {
                            events.push(StreamEvent::ReasoningDelta(text));
                        }
                    }
                }
            },
            _ => {},
        }
        Ok(None)
    }

    pub(super) fn decode(
        &mut self,
        data: &str,
        pending: &Arguments,
        event_name: Option<&str>,
    ) -> Result<Vec<StreamEvent>> {
        if data == "[DONE]" {
            return Err(Error::UnexpectedEof);
        }
        let evt: Value = serde_json::from_str(data).map_err(|_| protocol())?;
        let kind = match (event_name, evt.get("type")) {
            (Some(name), None) if evt.is_object() => name,
            (name, Some(Value::String(kind))) if name.is_none_or(|n| n == kind) => kind.as_str(),
            _ => return Err(protocol()),
        };
        // A named SSE event can carry the response directly. Treat bare
        // terminal status and output exactly like the nested snapshot.
        let response = if kind == "response.completed" && evt.get("response").is_none() {
            &evt
        } else {
            &evt["response"]
        };
        if !evt["error"].is_null()
            || !response["error"].is_null()
            || !response["incomplete_details"].is_null()
            || matches!(
                kind,
                "error" | "response.failed" | "response.incomplete" | "response.cancelled"
            )
            || matches!(
                response["status"].as_str(),
                Some("failed" | "incomplete" | "cancelled")
            )
        {
            return Err(transport::interrupted(&evt).unwrap_or_else(protocol));
        }
        if kind.is_empty()
            || [
                "output_index",
                "index",
                "item_index",
                "content_index",
                "summary_index",
            ]
            .iter()
            .any(|key| evt.get(*key).is_some_and(|v| !v.is_u64()))
        {
            return Err(protocol());
        }
        if let Some(snapshot) = evt.get("response") {
            self.usage.update(snapshot);
        }
        self.usage.update(&evt);
        let mut events = vec![];
        let index = compat::responses_output_index(&evt, 0);
        match kind {
            "response.reasoning_summary_text.delta"
            | "response.reasoning_text.delta"
            | "response.reasoning_summary_text.done"
            | "response.reasoning_text.done"
            | "response.output_text.delta"
            | "response.output_text.done" => {
                let (transcript, part_key, emit): (_, _, fn(String) -> StreamEvent) =
                    if kind.starts_with("response.output_text.") {
                        (&mut self.visible, "content_index", StreamEvent::Delta)
                    } else if kind.starts_with("response.reasoning_summary_text.") {
                        (
                            &mut self.summary,
                            "summary_index",
                            StreamEvent::ReasoningDelta,
                        )
                    } else {
                        (
                            &mut self.reasoning,
                            "content_index",
                            StreamEvent::ReasoningDelta,
                        )
                    };
                let part = evt[part_key].as_u64().unwrap_or_default() as usize;
                let fragment = if kind.ends_with(".delta") {
                    Fragment::Delta(&evt["delta"])
                } else {
                    Fragment::Snapshot(&evt["text"])
                };
                if let Some(text) = transcript.append(index, part, fragment)? {
                    events.push(emit(text));
                }
            },
            "response.output_item.added" if evt["item"]["type"] == "function_call" => {
                let index = compat::responses_output_index(&evt, self.calls.len());
                self.item(index, &evt["item"], pending, &mut events)?;
            },
            "response.output_item.done" => {
                let call = self.final_item(index, &evt["item"], pending, &mut events)?;
                let explicit = compat::responses_output_index(&evt, usize::MAX);
                if explicit != usize::MAX
                    && self.calls.contains_key(&explicit)
                    && call != Some(explicit)
                {
                    return Err(protocol());
                }
            },
            "response.function_call_arguments.delta" => {
                let index = self.call_index(&evt)?;
                let delta = evt["delta"].as_str().ok_or_else(protocol)?;
                if !delta.is_empty() {
                    events.push(StreamEvent::ToolCallArgumentsDelta {
                        index,
                        delta: delta.into(),
                    });
                }
            },
            "response.function_call_arguments.done" => {
                Self::snapshot(
                    self.call_index(&evt)?,
                    &evt["arguments"],
                    pending,
                    &mut events,
                )?;
            },
            "response.completed" => {
                super::validate_completed(response)?;
                if let Some(items) = response["output"].as_array() {
                    // Only a missing output permits an abbreviated terminal.
                    // Reconcile by identity, since snapshots can compact indices.
                    let mut confirmed = BTreeSet::new();
                    for (index, item) in items.iter().enumerate() {
                        if let Some(call) = self.final_item(index, item, pending, &mut events)?
                            && !confirmed.insert(call)
                        {
                            return Err(protocol());
                        }
                    }
                    if confirmed.len() != self.calls.len() {
                        return Err(protocol());
                    }
                }
                events.extend(
                    self.calls
                        .keys()
                        .map(|&index| StreamEvent::ToolCallComplete { index }),
                );
                events.push(StreamEvent::Done(self.usage.finish()));
            },
            _ => {},
        }
        Ok(events)
    }
}
