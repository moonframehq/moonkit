//! Claude Code's logs: `projects/<folder>/<session>.jsonl`, and one of the
//! same form for each sub-agent under `<session>/subagents`.

use {
    crate::{
        Access, Address, Agent, AgentId, App, Approval, Event, Kind, Message, MessageId, Shared,
        Words,
        command::{self, Act},
        reader::NotUnderstood,
        words::{asked, only_local, reports, tagged, typed},
    },
    moonkit_time::UnixMillis,
    serde::Deserialize,
    serde_json::{Value, value::RawValue},
    std::collections::{HashMap, HashSet},
};

/// How a refused tool answers, in the person's place.
const REFUSED: &str = "The user doesn't want to";
const INTERRUPTED: &str = "[Request interrupted by user";

/// Most of a log is what was sent to the model and what tools answered.
/// Both stay unparsed until something in them is wanted.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Line<'a> {
    r#type: Option<String>,
    uuid: Option<String>,
    timestamp: Option<String>,
    session_id: Option<String>,
    agent_id: Option<String>,
    cwd: Option<String>,
    ai_title: Option<String>,
    #[serde(default)]
    is_meta: bool,
    #[serde(default)]
    is_compact_summary: bool,
    origin: Option<Origin>,
    #[serde(borrow)]
    message: Option<Said<'a>>,
    #[serde(borrow)]
    tool_use_result: Option<&'a RawValue>,
    attachment: Option<&'a RawValue>,
    #[serde(default)]
    sessions: Vec<Came>,
}

#[derive(Deserialize)]
struct Said<'a> {
    #[serde(borrow)]
    content: Option<&'a RawValue>,
    stop_reason: Option<String>,
}

/// Who a turn of the user is from. Older lines do not say.
#[derive(Deserialize)]
#[serde(rename_all = "kebab-case", tag = "kind")]
enum Origin {
    Human,
    TaskNotification,
    Peer(Peer),
    #[serde(other)]
    Other,
}

/// Another session, or a sub-agent of its own.
#[derive(Deserialize)]
struct Peer {
    name: Option<String>,
    body: Option<String>,
    /// The same in the log of who sent it.
    msg_id: Option<String>,
    /// The sub-agent it is from, where it is one of the agent's own.
    #[serde(rename = "senderTaskId")]
    task: Option<String>,
}

/// A session this one came out of.
#[derive(Debug, Deserialize)]
struct Came {
    id: String,
    via: String,
}

#[derive(Deserialize)]
struct Part<'a> {
    #[serde(default)]
    r#type: String,
    text: Option<String>,
    id: Option<String>,
    name: Option<String>,
    #[serde(borrow)]
    input: Option<&'a RawValue>,
    tool_use_id: Option<String>,
    is_error: Option<bool>,
    #[serde(borrow)]
    content: Option<&'a RawValue>,
}

/// A tool call that has not answered.
#[derive(Debug)]
enum Call {
    /// A sub-agent, and what it was started for.
    Agent(String),
    Question,
    Plan,
    Stop,
    Command(String),
    Message {
        to: String,
        words: Words,
    },
    Board {
        tool: String,
        board: String,
        access: Access,
    },
    /// One of no news, kept by name in case the person refuses it.
    Other(String),
}

#[derive(Debug, Default)]
pub(crate) struct Log {
    /// The agent whose log it is, once a line named it.
    me: Option<AgentId>,
    helper: bool,
    folder: Option<String>,
    /// Whether it was told with its folder, once it was told at all.
    introduced: Option<bool>,
    calls: HashMap<String, Call>,
    /// The short ids of the sub-agents it started.
    helpers: HashSet<String>,
    /// The calls that started them.
    started: HashSet<String>,
    /// Sessions it came out of, whose line has no time.
    came: Vec<Came>,
    /// A slash command, until the agent answers it. Many never reach it.
    command: Option<Message<Address>>,
}

/// One line's place in time, and what it tells.
struct Page<'a> {
    me: &'a AgentId,
    at: UnixMillis,
    /// The line's own id. Its messages count on from it.
    id: String,
    told: Vec<Event>,
}

impl Page<'_> {
    fn say(&mut self, from: Address, to: Address, kind: Kind, words: Words) {
        let message = self.message(from, to, kind, words);
        self.told.push(Event::Message(message));
    }

    /// A message between sessions, with the id both their logs give it.
    fn sent(&mut self, id: Option<&str>, from: Address, to: Address, words: Words) {
        let mut message = self.message(from, to, Kind::Message, words);
        if let Some(id) = id {
            message.id = MessageId::between(&message.id.0, id);
        }
        self.told.push(Event::Message(message));
    }

    fn message(&self, from: Address, to: Address, kind: Kind, words: Words) -> Message<Address> {
        Message {
            id: MessageId(format!("{}/{}", self.id, self.told.len())),
            at: self.at,
            from,
            to,
            kind,
            words,
        }
    }

    fn myself(&self) -> Address {
        Address::Agent(self.me.clone())
    }

    fn act(&mut self, act: Act) {
        self.say(self.myself(), act.to, act.kind, act.words);
    }
}

impl Log {
    /// Adds what the line tells to `told`: what it told before the part that
    /// was not understood stays.
    pub(crate) fn line(
        &mut self,
        bytes: &[u8],
        told: &mut Vec<Event>,
    ) -> Result<(), NotUnderstood> {
        // Copies of what was sent to the model: the longest lines, and no news.
        if bytes.starts_with(br#"{"type":"api-request"#) {
            return Ok(());
        }
        let line: Line<'_> = serde_json::from_slice(bytes)?;
        told.extend(self.about(&line));
        let Some(me) = self.me.clone() else {
            return Ok(());
        };
        let Some(at) = line.timestamp.as_deref().and_then(time) else {
            return Ok(());
        };
        // The first lines may come before the one that says the folder.
        if self
            .introduced
            .is_none_or(|folder| !folder && self.folder.is_some())
        {
            self.introduced = Some(self.folder.is_some());
            told.push(Event::Agent(Agent {
                folder: self.folder.clone(),
                since: Some(at),
                ..Agent::new(me.clone(), App::Claude)
            }));
        }
        told.extend(self.came(&me, at));
        let mut page = Page {
            me: &me,
            at,
            id: line
                .uuid
                .clone()
                .unwrap_or_else(|| format!("{me}@{}", at.0)),
            told: Vec::new(),
        };
        let read = match line.r#type.as_deref() {
            Some("user") => self.user(line, &mut page),
            Some("assistant") => {
                told.extend(self.command.take().map(Event::Message));
                self.assistant(line, &mut page)
            },
            Some("attachment") => self.attachment(&line, &mut page),
            _ => Ok(()),
        };
        told.append(&mut page.told);
        read
    }

    /// Whose log it is, and what it is called.
    fn about(&mut self, line: &Line<'_>) -> Vec<Event> {
        if self.me.is_none()
            && let Some(session) = &line.session_id
        {
            self.helper = line.agent_id.is_some();
            self.me = Some(match &line.agent_id {
                Some(id) => AgentId::claude_helper(session, id),
                None => AgentId(session.clone()),
            });
        }
        if self.folder.is_none() {
            self.folder.clone_from(&line.cwd);
        }
        if line.r#type.as_deref() == Some("derived-from") {
            self.came.extend(line.sessions.iter().map(|came| Came {
                id: came.id.clone(),
                via: came.via.clone(),
            }));
        }
        let (Some(me), Some(title)) = (&self.me, &line.ai_title) else {
            return Vec::new();
        };
        vec![Event::Agent(Agent {
            name: Some(title.clone()),
            ..Agent::new(me.clone(), App::Claude)
        })]
    }

    fn came(&mut self, me: &AgentId, at: UnixMillis) -> Vec<Event> {
        let mut told = Vec::new();
        for came in self.came.drain(..).filter(|came| came.id != me.0) {
            let other = AgentId(came.id);
            let kind = match came.via.as_str() {
                "resume" => Kind::Continued,
                // It was run as a program.
                "subprocess" => {
                    told.push(Event::Agent(Agent {
                        parent: Some(other.clone()),
                        ..Agent::new(me.clone(), App::Claude)
                    }));
                    Kind::Start
                },
                _ => continue,
            };
            told.push(Event::Message(Message {
                id: MessageId(format!("{other}>{me}")),
                at,
                from: Address::Agent(other),
                to: Address::Agent(me.clone()),
                kind,
                words: Words::Silent,
            }));
        }
        told
    }

    fn user(&mut self, line: Line<'_>, page: &mut Page<'_>) -> Result<(), NotUnderstood> {
        if line.is_compact_summary {
            return Ok(());
        }
        if let Some(Origin::Peer(peer)) = line.origin {
            return self.got(peer, page);
        }
        if line.is_meta {
            return Ok(());
        }
        let Some(content) = line.message.and_then(|message| message.content) else {
            return Ok(());
        };
        let mut texts = Vec::new();
        for part in parts(content)? {
            if part.r#type == "tool_result" {
                self.answered(&part, line.tool_use_result, page)?;
            } else if let Some(text) = part.text {
                texts.push(text);
            }
        }
        self.turn(line.origin, &texts, page)
    }

    /// What came to the agent as a turn of its user. It is told as the
    /// person's only where it says so, or does not say whose it is.
    fn turn(
        &mut self,
        origin: Option<Origin>,
        texts: &[String],
        page: &mut Page<'_>,
    ) -> Result<(), NotUnderstood> {
        let mut each = texts.iter();
        let note = each.find(|text| text.trim_start().starts_with("<task-notification>"));
        match (origin, note) {
            (Some(Origin::Peer(peer)), _) => return self.got(peer, page),
            (Some(Origin::Other), _) => return Err(NotUnderstood),
            (Some(Origin::TaskNotification) | None, Some(note)) => self.notified(note, page),
            (Some(Origin::TaskNotification), None) => {},
            (Some(Origin::Human) | None, _) => self.sent(texts, page),
        }
        Ok(())
    }

    /// A message from another session, or from a sub-agent of its own.
    fn got(&self, peer: Peer, page: &mut Page<'_>) -> Result<(), NotUnderstood> {
        let from = match (peer.task, peer.name) {
            (Some(task), _) => Address::Agent(self.helper_id(page.me, &task)),
            (None, Some(name)) => Address::Name(name),
            (None, None) => return Err(NotUnderstood),
        };
        let words = Words::new(&peer.body.unwrap_or_default());
        page.sent(peer.msg_id.as_deref(), from, page.myself(), words);
        Ok(())
    }

    /// Words the person sent the agent, or an app in their place.
    fn sent(&mut self, texts: &[String], page: &mut Page<'_>) {
        // What a sub-agent is asked is in the log of the one that asks.
        if self.helper {
            return;
        }
        if texts.iter().any(|text| only_local(text)) {
            self.command = None;
        }
        let words: Vec<&str> = texts.iter().map(|text| typed(text)).collect();
        let words = words.join("\n");
        let words = words.trim();
        if words.is_empty() {
            return;
        }
        let me = page.myself();
        // One that was not answered by now did not reach the agent, unless it
        // is what was stopped.
        let command = self.command.take();
        if let Some(asked) = asked(words) {
            let words = Words::new(&asked);
            self.command = Some(page.message(Address::User, me, Kind::Prompt, words));
            return;
        }
        if words.starts_with(INTERRUPTED) {
            page.told.extend(command.map(Event::Message));
            return page.say(Address::User, me, Kind::Stop, Words::Silent);
        }
        let reports = reports(words);
        if reports.is_empty() {
            return page.say(Address::User, me, Kind::Prompt, Words::new(words));
        }
        for report in reports {
            let from = Address::Brief(report.brief.to_owned());
            page.say(from, me.clone(), Kind::Report, Words::new(&report.said));
        }
    }

    /// A task of its own ended, or has news. Only some are sub-agents.
    fn notified(&mut self, note: &str, page: &mut Page<'_>) {
        let me = page.myself();
        let call = tagged(note, "tool-use-id");
        let helper = tagged(note, "task-id").filter(|task| {
            self.helpers.contains(*task) || call.is_some_and(|call| self.started.contains(call))
        });
        let Some(helper) = helper else {
            let summary = tagged(note, "summary").unwrap_or_default();
            return page.say(me.clone(), me, Kind::Woken, Words::new(summary));
        };
        let from = Address::Agent(self.helper_id(page.me, helper));
        let result = tagged(note, "result").or(tagged(note, "summary"));
        let kind = match tagged(note, "status") {
            Some("failed") => Kind::Failure,
            Some("killed" | "stopped") => Kind::Stop,
            _ => Kind::Answer,
        };
        page.say(from, me, kind, Words::new(result.unwrap_or_default()));
    }

    /// Sub-agents of a sub-agent are kept under the same session.
    fn helper_id(&self, me: &AgentId, id: &str) -> AgentId {
        let session = me.0.split_once('/').map_or(me.0.as_str(), |(id, _)| id);
        AgentId::claude_helper(session, id)
    }

    fn assistant(&mut self, line: Line<'_>, page: &mut Page<'_>) -> Result<(), NotUnderstood> {
        let Some(message) = line.message else {
            return Ok(());
        };
        // `tool_use` and `pause_turn` go on.
        let last = matches!(
            message.stop_reason.as_deref(),
            Some("end_turn" | "stop_sequence" | "max_tokens" | "refusal")
        );
        let Some(content) = message.content else {
            return Ok(());
        };
        for part in parts(content)? {
            match (part.r#type.as_str(), part.id, part.name, part.input) {
                ("tool_use", Some(id), Some(name), Some(input)) => {
                    self.called(id, name, input, page)?;
                },
                ("text", ..) if last && !self.helper => {
                    let words = Words::new(part.text.as_deref().unwrap_or_default());
                    if words != Words::Silent {
                        page.say(page.myself(), Address::User, Kind::Reply, words);
                    }
                },
                _ => {},
            }
        }
        Ok(())
    }

    fn called(
        &mut self,
        id: String,
        name: String,
        input: &RawValue,
        page: &mut Page<'_>,
    ) -> Result<(), NotUnderstood> {
        let me = page.myself();
        let board = |tool, access| {
            let input: Value = serde_json::from_str(input.get())?;
            let board = string(&input, "board").to_owned();
            Ok::<_, NotUnderstood>(Call::Board {
                tool,
                board,
                access,
            })
        };
        let call = match name.as_str() {
            "Agent" | "Task" => {
                let input: Value = serde_json::from_str(input.get())?;
                let to = Address::Call(id.clone());
                page.say(me, to, Kind::Task, Words::new(string(&input, "prompt")));
                Call::Agent(string(&input, "description").to_owned())
            },
            "SendMessage" => {
                let input: Value = serde_json::from_str(input.get())?;
                let words = [string(&input, "message"), string(&input, "content")];
                let words = words.into_iter().find(|words| !words.is_empty());
                Call::Message {
                    to: string(&input, "to").to_owned(),
                    words: Words::new(words.unwrap_or(string(&input, "summary"))),
                }
            },
            "AskUserQuestion" => {
                let input: Value = serde_json::from_str(input.get())?;
                let asked = lines(input["questions"].as_array(), "question");
                page.say(me, Address::User, Kind::Question, Words::new(&asked));
                Call::Question
            },
            "ExitPlanMode" => {
                let input: Value = serde_json::from_str(input.get())?;
                let plan = Words::new(string(&input, "plan"));
                page.say(me, Address::User, Kind::Plan(Approval::Asked), plan);
                Call::Plan
            },
            "TaskStop" => Call::Stop,
            "Bash" => {
                let input: Value = serde_json::from_str(input.get())?;
                let command = string(&input, "command");
                if command::matters(command) {
                    Call::Command(command.to_owned())
                } else {
                    Call::Other(name)
                }
            },
            _ if name.ends_with("__board_change") => board(name, Access::Changed)?,
            _ if name.ends_with("__board_read") => board(name, Access::Read)?,
            _ => Call::Other(name),
        };
        self.calls.insert(id, call);
        Ok(())
    }

    /// Who a message is sent to: a sub-agent by its short id, or a name.
    fn addressee(&self, me: &AgentId, to: &str) -> Address {
        if self.helpers.contains(to) {
            return Address::Agent(self.helper_id(me, to));
        }
        Address::Name(to.to_owned())
    }

    fn answered(
        &mut self,
        part: &Part<'_>,
        result: Option<&RawValue>,
        page: &mut Page<'_>,
    ) -> Result<(), NotUnderstood> {
        let Some(id) = &part.tool_use_id else {
            return Ok(());
        };
        let Some(call) = self.calls.remove(id) else {
            return Ok(());
        };
        let failed = part.is_error == Some(true);
        let me = page.myself();
        let text = |part: &Part<'_>| part.content.map_or(Ok(String::new()), text_of);
        let refused = failed && text(part)?.starts_with(REFUSED);
        let approval = match failed {
            true => Approval::Refused,
            false => Approval::Given,
        };
        match call {
            Call::Plan => {
                let kind = Kind::Plan(approval);
                page.say(Address::User, me, kind, Words::Silent);
            },
            _ if refused => {
                let helper = matches!(call, Call::Agent(_));
                let tool = match call {
                    Call::Agent(_) => "Agent".to_owned(),
                    Call::Question => "AskUserQuestion".to_owned(),
                    Call::Stop => "TaskStop".to_owned(),
                    Call::Command(command) => command,
                    Call::Message { .. } => "SendMessage".to_owned(),
                    Call::Board { tool, .. } => tool,
                    Call::Other(name) => name,
                    Call::Plan => return Ok(()),
                };
                let kind = Kind::Permission(Approval::Refused);
                page.say(Address::User, me, kind, Words::new(&tool));
                // It was asked and will not answer.
                if helper {
                    let to = Address::Call(id.clone());
                    page.say(Address::User, to, Kind::Stop, Words::Silent);
                }
            },
            Call::Agent(_) if failed => {
                let from = Address::Call(id.clone());
                page.say(from, me, Kind::Failure, Words::new(&text(part)?));
            },
            Call::Agent(purpose) => {
                self.helper_answered(id, purpose, part, result, page)?;
            },
            Call::Question if failed => {},
            Call::Question => {
                let result = value(result)?;
                let answers = result["answers"].as_object().into_iter().flatten();
                let answers: Vec<&str> = answers.filter_map(|(_, said)| said.as_str()).collect();
                let words = Words::new(&answers.join("\n"));
                page.say(Address::User, me, Kind::Answer, words);
            },
            Call::Stop => {
                let task = value(result)?;
                let task = string(&task, "task_id");
                if self.helpers.contains(task) {
                    let to = Address::Agent(self.helper_id(page.me, task));
                    page.say(me, to, Kind::Stop, Words::Silent);
                }
            },
            Call::Command(_) | Call::Message { .. } | Call::Board { .. } if failed => {},
            Call::Message { to, words } => {
                let mut result = value(result)?;
                if !result.is_object() {
                    result = serde_json::from_str(&text(part)?).unwrap_or_default();
                }
                if result["success"] == false {
                    return Ok(());
                }
                // It says which sub-agent, where it was called by a name.
                let helper = string(&result["pin"], "id");
                let to = match self.helpers.contains(helper) {
                    true => helper,
                    false => &to,
                };
                let to = self.addressee(page.me, to);
                page.sent(result["msg_id"].as_str(), me, to, words);
            },
            Call::Board { board, access, .. } => {
                let to = Address::Shared(Shared::Board(board));
                page.say(me, to, Kind::Shared(access), Words::Silent);
            },
            Call::Command(command) => {
                for act in command::acts(&command, &text(part)?) {
                    page.act(act);
                }
            },
            Call::Other(_) => {},
        }
        Ok(())
    }

    /// A sub-agent's answer says which one it is, whether it is done or was
    /// only sent to the background.
    fn helper_answered(
        &mut self,
        call: &str,
        purpose: String,
        part: &Part<'_>,
        result: Option<&RawValue>,
        page: &mut Page<'_>,
    ) -> Result<(), NotUnderstood> {
        let result = value(result)?;
        let short = string(&result, "agentId");
        let from = Address::Call(call.to_owned());
        if !short.is_empty() {
            let agent = self.helper_id(page.me, short);
            page.told.push(Event::Agent(Agent {
                name: Some(purpose).filter(|purpose| !purpose.is_empty()),
                parent: Some(page.me.clone()),
                ..Agent::new(agent.clone(), App::Claude)
            }));
            page.told.push(Event::Found {
                address: from.clone(),
                agent,
            });
            // Its id may be written to later, done or not.
            self.helpers.insert(short.to_owned());
            self.started.insert(call.to_owned());
        }
        let done = result["isAsync"] != true && string(&result, "status") != "async_launched";
        if !done {
            return Ok(());
        }
        let said = lines(result["content"].as_array(), "text");
        let said = match said.is_empty() {
            true => part.content.map_or(Ok(String::new()), text_of)?,
            false => said,
        };
        page.say(from, page.myself(), Kind::Answer, Words::new(&said));
        Ok(())
    }

    /// What came while the agent worked waits, and is given in an attachment.
    fn attachment(&mut self, line: &Line<'_>, page: &mut Page<'_>) -> Result<(), NotUnderstood> {
        let Some(attachment) = line
            .attachment
            .filter(|attachment| attachment.get().contains("\"queued_command\""))
        else {
            return Ok(());
        };
        let mut attachment: Value = serde_json::from_str(attachment.get())?;
        if attachment["type"] != "queued_command" {
            return Ok(());
        }
        let origin: Option<Origin> = serde_json::from_value(attachment["origin"].take())?;
        // Said to be no words of the person's, and so passed over otherwise.
        if let Some(Origin::Peer(peer)) = origin {
            return self.got(peer, page);
        }
        if attachment["isMeta"] == true {
            return Ok(());
        }
        if let Some(id) = attachment["source_uuid"].as_str() {
            id.clone_into(&mut page.id);
        }
        let text = text(&attachment["prompt"]);
        self.turn(origin, &[text], page)
    }
}

/// Milliseconds of a time as the logs write it.
pub(crate) fn time(text: &str) -> Option<UnixMillis> {
    let at = chrono::DateTime::parse_from_rfc3339(text).ok()?;
    Some(UnixMillis(at.timestamp_millis()))
}

/// A message's content, which is its text alone or a list of parts.
fn parts(content: &RawValue) -> Result<Vec<Part<'_>>, NotUnderstood> {
    if !content.get().starts_with('"') {
        return Ok(serde_json::from_str(content.get())?);
    }
    Ok(vec![Part {
        r#type: "text".to_owned(),
        text: Some(serde_json::from_str(content.get())?),
        id: None,
        name: None,
        input: None,
        tool_use_id: None,
        is_error: None,
        content: None,
    }])
}

fn text_of(content: &RawValue) -> Result<String, NotUnderstood> {
    let texts: Vec<String> = parts(content)?
        .into_iter()
        .filter_map(|part| part.text)
        .collect();
    Ok(texts.join("\n"))
}

fn value(raw: Option<&RawValue>) -> Result<Value, NotUnderstood> {
    Ok(raw.map_or(Ok(Value::Null), |raw| serde_json::from_str(raw.get()))?)
}

pub(crate) fn string<'a>(value: &'a Value, key: &str) -> &'a str {
    value[key].as_str().unwrap_or_default()
}

/// What is a text alone or a list of parts that hold one.
pub(crate) fn text(value: &Value) -> String {
    match value.as_str() {
        Some(text) => text.to_owned(),
        None => lines(value.as_array(), "text"),
    }
}

/// The strings under `key` in each of `values`, a line each.
pub(crate) fn lines(values: Option<&Vec<Value>>, key: &str) -> String {
    let values = values.into_iter().flatten();
    let texts: Vec<&str> = values.filter_map(|value| value[key].as_str()).collect();
    texts.join("\n")
}
