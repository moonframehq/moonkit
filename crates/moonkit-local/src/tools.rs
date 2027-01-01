//! Translate the fenced local tool grammar into native call events. The
//! runner still validates arguments and obtains permission before dispatch.
use {
    crate::{LocalLlmConfig, provider::Request},
    moonkit_llm::{ChatMessage, Error, Result, StreamEvent},
    moonkit_providers::local::build_tool_call_grammar,
    serde_json::Value,
    std::sync::atomic::{AtomicU64, Ordering},
    tokio::sync::mpsc::Sender,
};

const START: &str = "```tool_call\n";
const END: &str = "\n```";

pub(super) struct Prompt<'a> {
    pub text: String,
    pub names: Vec<&'a str>,
    pub grammar: Option<String>,
}

impl<'a> Prompt<'a> {
    pub fn new(config: &LocalLlmConfig, request: &'a Request) -> Result<Self> {
        let mut names = Vec::new();
        for tool in &request.tools {
            let def = tool.get("function").unwrap_or(tool);
            let name = def["name"]
                .as_str()
                .filter(|n| !n.trim().is_empty())
                .ok_or(Error::EmptyToolName)?;
            if !def["parameters"].is_object() || names.contains(&name) {
                return Err(Error::InvalidRequest("invalid local tool schema".into()));
            }
            names.push(name);
        }
        let grammar = build_tool_call_grammar(&names);
        let instruction = if names.is_empty() {
            None
        } else {
            let schemas = serde_json::to_string(&request.tools)
                .map_err(|_| Error::InvalidRequest("invalid local tool schema".into()))?;
            Some(format!(
                "Available tools: {}\nTo call a tool use exactly this syntax with its name and JSON arguments:\n{START}{{\"tool\":\"name\",\"arguments\":{{}}}}{END}",
                crate::config::prompt_json(schemas)
            ))
        };
        let text = config
            .render(&request.messages, instruction)
            .map_err(|_| Error::InvalidRequest("unsupported local input".into()))?;
        Ok(Self {
            text,
            names,
            grammar,
        })
    }
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct Call {
    tool: String,
    arguments: serde_json::Map<String, Value>,
}

pub(super) struct Output<'a> {
    tx: &'a Sender<StreamEvent>,
    names: &'a [&'a str],
    history: &'a [ChatMessage],
    pending: String,
    index: usize,
}
impl<'a> Output<'a> {
    pub fn new(
        tx: &'a Sender<StreamEvent>,
        names: &'a [&'a str],
        history: &'a [ChatMessage],
    ) -> Self {
        Self {
            tx,
            names,
            history,
            pending: String::new(),
            index: 0,
        }
    }

    fn send(&self, event: StreamEvent) -> Result<()> {
        self.tx.blocking_send(event).map_err(|_| Error::Cancelled)
    }

    pub fn push(&mut self, text: &str) -> Result<()> {
        if text.is_empty() {
            return Ok(());
        }
        if self.names.is_empty() {
            return self.send(StreamEvent::Delta(text.into()));
        }
        // A closing fence may straddle two tokens. Skip the already
        // scanned body except for the possible prefix of the delimiter.
        let mut scanned = self
            .pending
            .len()
            .saturating_sub(START.len() + END.len() - 1);
        self.pending.push_str(text);
        loop {
            let Some(offset) = self.pending.find('`') else {
                if !self.pending.is_empty() {
                    let text = std::mem::take(&mut self.pending);
                    self.send(StreamEvent::Delta(text))?;
                }
                return Ok(());
            };
            if offset > 0 {
                let text = self.pending.drain(..offset).collect();
                self.send(StreamEvent::Delta(text))?;
            }
            if START.starts_with(&self.pending) {
                return Ok(());
            }
            let Some(body) = self.pending.strip_prefix(START) else {
                self.pending.remove(0);
                self.send(StreamEvent::Delta("`".into()))?;
                continue;
            };
            let start = body.floor_char_boundary(scanned);
            let Some(end) = body[start..].find(END) else {
                return Ok(());
            };
            scanned = 0;
            let json = &body[..start + end];
            let call: Call = serde_json::from_str(json)
                .map_err(|_| Error::Protocol("invalid local tool call".into()))?;
            if !self.names.contains(&call.tool.as_str()) {
                return Err(Error::InactiveTool { name: call.tool });
            }
            self.pending.drain(..START.len() + json.len() + END.len());
            static NEXT: AtomicU64 = AtomicU64::new(1);
            let index = self.index;
            self.index += 1;
            self.send(StreamEvent::ToolCallStart {
                id: next_call_id(self.history, &NEXT),
                name: call.tool,
                index,
                metadata: None,
            })?;
            self.send(StreamEvent::ToolCallArgumentsDelta {
                index,
                delta: Value::Object(call.arguments).to_string(),
            })?;
            self.send(StreamEvent::ToolCallComplete { index })?;
        }
    }

    pub fn finish(self) -> Result<()> {
        if self.pending.starts_with(START.trim_end()) {
            return Err(Error::UnexpectedEof);
        }
        if !self.pending.is_empty() {
            // An ordinary Markdown code span can end on a backtick.
            self.send(StreamEvent::Delta(self.pending.clone()))?;
        }
        Ok(())
    }
}

// The service can restart while an assistant turn is still in history.
// Avoid reusing an ID even when compaction retained only its result.
fn next_call_id(messages: &[ChatMessage], next: &AtomicU64) -> String {
    let mut used = std::collections::HashSet::new();
    for message in messages {
        match message {
            ChatMessage::Assistant { tool_calls, .. } => {
                used.extend(tool_calls.iter().map(|call| call.id.as_str()));
            },
            ChatMessage::Tool { tool_call_id, .. } => {
                used.insert(tool_call_id.as_str());
            },
            ChatMessage::System { .. } | ChatMessage::User { .. } => {},
        }
    }
    loop {
        let id = format!("local-{}", next.fetch_add(1, Ordering::Relaxed));
        if !used.contains(id.as_str()) {
            return id;
        }
    }
}

#[cfg(test)]
mod tests;
