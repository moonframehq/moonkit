//! Codex's logs: `sessions/<year>/<month>/<day>/rollout-<time>-<id>.jsonl`,
//! one for each agent. What agents say to each other is mostly encrypted, but
//! not who, to whom, when and why.

use {
    crate::{
        Address, Agent, AgentId, App, Event, Kind, Message, MessageId, Words,
        claude::{lines, string, text, time},
        command,
        reader::NotUnderstood,
        words::{reports, typed},
    },
    moonkit_time::UnixMillis,
    serde::Deserialize,
    serde_json::{Value, value::RawValue},
    std::collections::HashMap,
};

const ROOT: &str = "/root";

#[derive(Deserialize)]
struct Line<'a> {
    timestamp: Option<String>,
    r#type: String,
    #[serde(borrow)]
    payload: Option<&'a RawValue>,
}

/// What a line is about, before the rest of it is read.
#[derive(Deserialize)]
struct Head {
    r#type: Option<String>,
    role: Option<String>,
}

#[derive(Debug, Default)]
pub(crate) struct Log {
    about: Option<About>,
    /// Calls that reach another chat, until they answer.
    calls: HashMap<String, String>,
    /// Whether the lines are now ones a sub-agent was started with, copied
    /// from its parent's log.
    copied: bool,
}

#[derive(Clone, Debug)]
struct About {
    me: AgentId,
    /// The session whose sub-agents share its paths: its own for a root.
    tree: AgentId,
    helper: bool,
    /// A sub-agent's path in that session.
    path: Option<String>,
}

struct Page {
    about: About,
    at: UnixMillis,
    told: Vec<Event>,
}

impl Page {
    fn say(&mut self, id: &str, from: Address, to: Address, kind: Kind, words: Words) {
        self.told.push(Event::Message(Message {
            id: MessageId(format!("{}/{id}/{}", self.about.me, self.told.len())),
            at: self.at,
            from,
            to,
            kind,
            words,
        }));
    }

    fn myself(&self) -> Address {
        Address::Agent(self.about.me.clone())
    }

    fn path(&self, path: &str) -> Address {
        if path == ROOT {
            return Address::Agent(self.about.tree.clone());
        }
        Address::Path {
            session: self.about.tree.clone(),
            path: path.to_owned(),
        }
    }
}

impl Log {
    pub(crate) fn line(
        &mut self,
        bytes: &[u8],
        told: &mut Vec<Event>,
    ) -> Result<(), NotUnderstood> {
        let line: Line<'_> = serde_json::from_slice(bytes)?;
        let (Some(at), Some(payload)) = (line.timestamp.as_deref().and_then(time), line.payload)
        else {
            return Ok(());
        };
        let Some(about) = &self.about else {
            if line.r#type != "session_meta" {
                return Ok(());
            }
            let (about, mut who) = introduce(&serde_json::from_str(payload.get())?, at)?;
            self.about = Some(about);
            told.append(&mut who);
            return Ok(());
        };
        // Only the first is its own: a sub-agent's log goes on with its
        // parent's.
        if line.r#type == "session_meta" {
            self.copied = about.helper;
            return Ok(());
        }
        if !matches!(line.r#type.as_str(), "response_item" | "event_msg") {
            return Ok(());
        }
        let head: Head = serde_json::from_str(payload.get())?;
        let mut page = Page {
            about: about.clone(),
            at,
            told: Vec::new(),
        };
        let whole = || serde_json::from_str::<Value>(payload.get());
        if self.copied {
            // Either is the first line that can only be its own.
            self.copied = match head.r#type.as_deref() {
                Some("thread_settings_applied") => whole()?["thread_id"] != about.me.0,
                Some("agent_message") => whole()?["recipient"].as_str() != about.path.as_deref(),
                _ => true,
            };
        }
        if self.copied {
            return Ok(());
        }
        match (head.r#type.as_deref(), head.role.as_deref()) {
            (Some("agent_message"), _) if line.r#type == "response_item" => {
                between(&whole()?, &mut page);
            },
            (Some("message"), Some("user")) => prompt(&whole()?, &mut page),
            (Some("task_complete"), _) => reply(&whole()?, &mut page),
            // One that stops with its parent does not say who stopped it.
            (Some("turn_aborted"), _) if !page.about.helper => {
                let turn = whole()?;
                let (to, id) = (page.myself(), string(&turn, "turn_id"));
                page.say(id, Address::User, to, Kind::Stop, Words::Silent);
            },
            (Some("function_call" | "custom_tool_call"), _) => self.called(&whole()?, &mut page),
            (Some("function_call_output" | "custom_tool_call_output"), _)
                if !self.calls.is_empty() =>
            {
                self.answered(&whole()?, &mut page);
            },
            _ => {},
        }
        told.append(&mut page.told);
        Ok(())
    }

    fn called(&mut self, call: &Value, page: &mut Page) {
        let id = string(call, "call_id");
        let given = string(call, "arguments");
        let input: Value = serde_json::from_str(given).unwrap_or_default();
        let me = page.myself();
        match string(call, "name") {
            "request_user_input" | "request_user_input_async" => {
                let questions = input["questions"].as_array();
                let asked = match lines(questions, "question") {
                    asked if asked.is_empty() => lines(questions, "title"),
                    asked => asked,
                };
                page.say(id, me, Address::User, Kind::Question, Words::new(&asked));
            },
            "send_message_to_user_async" => {
                let words = Words::new(string(&input, "message"));
                page.say(id, me, Address::User, Kind::Message, words);
            },
            "interrupt_agent" | "close_agent" => {
                let to = page.path(string(&input, "target"));
                page.say(id, me, to, Kind::Stop, Words::Silent);
            },
            _ => {
                // A command, or a script that holds one.
                let script = string(call, "input");
                let command = [string(&input, "cmd"), string(&input, "command"), script]
                    .into_iter()
                    .find(|command| command::matters(command));
                if let Some(command) = command {
                    self.calls.insert(id.to_owned(), command.to_owned());
                }
            },
        }
    }

    fn answered(&mut self, answer: &Value, page: &mut Page) {
        let id = string(answer, "call_id");
        let Some(command) = self.calls.remove(id) else {
            return;
        };
        let Some(output) = command::output(&text(&answer["output"])) else {
            return;
        };
        for act in command::acts(&command, &output) {
            page.say(id, page.myself(), act.to, act.kind, act.words);
        }
    }
}

fn introduce(meta: &Value, at: UnixMillis) -> Result<(About, Vec<Event>), NotUnderstood> {
    let me = meta["id"].as_str().ok_or(NotUnderstood)?;
    let me = AgentId(me.to_owned());
    let spawn = &meta["source"]["subagent"]["thread_spawn"];
    let parent = spawn["parent_thread_id"].as_str();
    let path = spawn["agent_path"].as_str();
    let tree = meta["session_id"]
        .as_str()
        .filter(|_| parent.is_some())
        .map_or_else(|| me.clone(), |id| AgentId(id.to_owned()));
    // The path ends in what it is for; the nickname is a name from a list.
    let name = path.and_then(|path| path.rsplit('/').next());
    let mut told = vec![Event::Agent(Agent {
        name: name.or(spawn["agent_nickname"].as_str()).map(str::to_owned),
        parent: parent.map(|id| AgentId(id.to_owned())),
        folder: meta["cwd"].as_str().map(str::to_owned),
        since: Some(at),
        ..Agent::new(me.clone(), App::Codex)
    })];
    if let Some(path) = path {
        told.push(Event::Found {
            address: Address::Path {
                session: tree.clone(),
                path: path.to_owned(),
            },
            agent: me.clone(),
        });
    }
    let helper = !meta["source"]["subagent"].is_null();
    let about = About {
        me,
        tree,
        helper,
        path: path.map(str::to_owned),
    };
    Ok((about, told))
}

/// A message from one agent to another, as the one it is for got it. It
/// begins with lines that say what it is, and ends in the words or, apart from
/// them, the words encrypted.
fn between(message: &Value, page: &mut Page) {
    let text = lines(message["content"].as_array(), "text");
    let (about, said) = text.split_once("Payload:").unwrap_or((&text, ""));
    let kind = about
        .lines()
        .find_map(|line| line.strip_prefix("Message Type:"))
        .map(str::trim);
    let kind = match kind {
        Some("NEW_TASK") => Kind::Task,
        Some("FINAL_ANSWER") => Kind::Answer,
        _ => Kind::Message,
    };
    let sealed = message["content"]
        .as_array()
        .is_some_and(|parts| parts.iter().any(|part| part["type"] == "encrypted_content"));
    let mut words = Words::new(said);
    if sealed && words == Words::Silent {
        words = Words::Sealed;
    }
    let from = page.path(string(message, "author"));
    let to = page.path(string(message, "recipient"));
    page.say(string(message, "id"), from, to, kind, words);
}

fn prompt(message: &Value, page: &mut Page) {
    // A sub-agent's log begins with what its parent was asked.
    if page.about.helper {
        return;
    }
    let texts = message["content"].as_array().into_iter().flatten();
    let texts: Vec<&str> = texts
        .filter_map(|part| part["text"].as_str())
        .map(typed)
        .collect();
    let words = texts.join("\n");
    let words = words.trim();
    // Codex tells the agent of a stop in the person's place.
    if words.is_empty() || words.starts_with("<turn_aborted>") {
        return;
    }
    let me = page.myself();
    let at = page.at.0.to_string();
    let id = message["id"].as_str().unwrap_or(&at);
    let reports = reports(words);
    if reports.is_empty() {
        return page.say(id, Address::User, me, Kind::Prompt, Words::new(words));
    }
    for report in reports {
        let from = Address::Brief(report.brief.to_owned());
        page.say(id, from, me.clone(), Kind::Report, Words::new(&report.said));
    }
}

fn reply(turn: &Value, page: &mut Page) {
    // What a sub-agent ends with is its answer, in its parent's log.
    if page.about.helper {
        return;
    }
    let words = Words::new(string(turn, "last_agent_message"));
    if words != Words::Silent {
        let id = string(turn, "turn_id");
        page.say(id, page.myself(), Address::User, Kind::Reply, words);
    }
}
