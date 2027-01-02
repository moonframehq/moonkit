//! What is outside the store and outlives every process: the model and the
//! tools, which note what reached them in files of their own.
use {
    super::super::process,
    async_trait::async_trait,
    moonkit_harness::{Approval, Host, RunnerEvent, ToolOutcome, Turn},
    moonkit_llm::{
        ChatMessage, CompletionResponse, Error, EventStream, LlmProvider, StreamEvent, ToolCall,
        Usage,
    },
    moonkit_lumen::durable::{Action, Replay, RunHost, ToolPolicy},
    serde::{Deserialize, Serialize},
    serde_json::{Value, json},
    std::{
        fs::{self, OpenOptions},
        io::{ErrorKind, Write},
        path::{Path, PathBuf},
        sync::Arc,
        time::{Duration, Instant},
    },
};

#[derive(Clone, Debug)]
pub(super) struct Notes(pub PathBuf);

impl Notes {
    /// One line in one write, which a killed process leaves whole.
    pub fn add(&self, file: &str, line: &str) {
        let mut options = OpenOptions::new();
        let mut file = options
            .append(true)
            .create(true)
            .open(self.0.join(file))
            .unwrap();
        file.write_all(format!("{line}\n").as_bytes()).unwrap();
    }

    pub fn read(&self, file: &str) -> Vec<String> {
        match fs::read_to_string(self.0.join(file)) {
            Ok(text) => text.lines().map(str::to_owned).collect(),
            Err(error) if error.kind() == ErrorKind::NotFound => Vec::new(),
            Err(error) => panic!("{error}"),
        }
    }

    pub fn requests(&self) -> Vec<Vec<ChatMessage>> {
        let lines = self.read("requests").into_iter();
        lines
            .map(|line| serde_json::from_str(&line).unwrap())
            .collect()
    }
}

pub(super) fn results(messages: &[ChatMessage]) -> usize {
    let results = messages
        .iter()
        .filter(|message| matches!(message, ChatMessage::Tool { .. }));
    results.count()
}

/// One of the calls that the model makes in its one batch.
#[derive(Clone, Serialize, Deserialize)]
pub(super) struct Planned {
    pub id: String,
    pub tool: String,
    /// How much the tool returns.
    pub bytes: usize,
}

impl Planned {
    pub fn outcome(&self) -> ToolOutcome {
        ToolOutcome::Success(json!({ "did": self.id, "text": "x".repeat(self.bytes) }))
    }
}

/// Asks for the planned calls in one response, then answers.
struct Model {
    notes: Notes,
    calls: Vec<Planned>,
}

impl Model {
    fn answer(&self, messages: &[ChatMessage]) -> CompletionResponse {
        let request = serde_json::to_string(messages).unwrap();
        self.notes.add("requests", &request);
        // Different for each request, so that the sum shows which counted.
        let used = |tokens| Usage {
            input_tokens: tokens,
            output_tokens: tokens + 1,
            cache_read_tokens: tokens + 2,
            cache_write_tokens: tokens + 3,
        };
        if results(messages) > 0 {
            return CompletionResponse {
                text: Some("done".into()),
                reasoning: None,
                tool_calls: Vec::new(),
                usage: used(1_000),
            };
        }
        let calls = self.calls.iter().map(|call| ToolCall {
            id: call.id.clone(),
            name: call.tool.clone(),
            arguments: json!({ "path": call.id }),
            argument_diagnostic: None,
            metadata: None,
        });
        CompletionResponse {
            text: None,
            reasoning: None,
            tool_calls: calls.collect(),
            usage: used(10),
        }
    }
}

#[async_trait]
impl LlmProvider for Model {
    fn name(&self) -> &str {
        "scripted"
    }

    fn id(&self) -> &str {
        "model"
    }

    fn supports_tools(&self) -> bool {
        true
    }

    async fn complete(
        &self,
        messages: &[ChatMessage],
        _: &[Value],
    ) -> Result<CompletionResponse, Error> {
        Ok(self.answer(messages))
    }

    fn stream(&self, messages: Vec<ChatMessage>) -> EventStream<'_> {
        self.stream_with_tools(messages, Vec::new())
    }

    fn stream_with_tools(&self, messages: Vec<ChatMessage>, _: Vec<Value>) -> EventStream<'_> {
        let response = self.answer(&messages);
        let mut events = Vec::new();
        events.extend(response.text.map(StreamEvent::Delta));
        for (index, call) in response.tool_calls.into_iter().enumerate() {
            events.push(StreamEvent::ToolCallStart {
                id: call.id,
                name: call.name,
                index,
                metadata: None,
            });
            let delta = call.arguments.to_string();
            events.push(StreamEvent::ToolCallArgumentsDelta { index, delta });
            events.push(StreamEvent::ToolCallComplete { index });
        }
        events.push(StreamEvent::Done(response.usage));
        Box::pin(futures_util::stream::iter(events))
    }
}

/// The application in one process.
pub(super) struct Application {
    notes: Notes,
    calls: Vec<Planned>,
    iterations: usize,
    /// The call that is running when the process is killed.
    hangs: Option<String>,
    started: Instant,
}

impl Application {
    pub fn new(root: &Path, calls: &[Planned], iterations: usize, hangs: Option<String>) -> Self {
        Self {
            notes: Notes(root.into()),
            calls: calls.into(),
            iterations,
            hangs,
            started: Instant::now(),
        }
    }
}

#[async_trait]
impl Host for Application {
    fn event(&self, _: RunnerEvent) {}

    /// Stands still, so that every run has used the same time.
    fn now(&self) -> Instant {
        self.started
    }

    async fn sleep(&self, _: Duration) {
        std::future::pending().await
    }

    async fn approve(&self, _: &ToolCall) -> Approval {
        Approval::Allow
    }

    async fn execute(&self, call: &ToolCall) -> ToolOutcome {
        self.notes.add("begun", &call.id);
        if self.hangs.as_ref() == Some(&call.id) {
            process::wait_for_the_kill(&format!("call {}", call.id));
        }
        self.notes.add("ended", &call.id);
        let planned = self.calls.iter().find(|planned| planned.id == call.id);
        planned.unwrap().outcome()
    }
}

#[async_trait]
impl RunHost for Application {
    fn turn(&self) -> Turn {
        let model = Model {
            notes: self.notes.clone(),
            calls: self.calls.clone(),
        };
        let mut turn = Turn::new(Arc::new(model), vec![ChatMessage::user("please")]);
        turn.tools = ["edit", "read"]
            .map(|name| json!({"name": name, "parameters": {"type": "object"}}))
            .into();
        // Whole results go in the log.
        turn.limits.max_tool_result_bytes = 1_000_000;
        turn.limits.max_parallel_tools = 1;
        turn.limits.max_iterations = self.iterations;
        turn
    }

    fn account(&self, _: &Arc<dyn LlmProvider>) -> Option<String> {
        Some("account".into())
    }

    fn policy(&self, call: &ToolCall) -> ToolPolicy {
        ToolPolicy {
            action: Action {
                tool: call.name.clone(),
                target: Some(call.id.clone()),
            },
            replay: match call.name.as_str() {
                "read" => Replay::Allowed,
                _ => Replay::Never,
            },
        }
    }
}
