use {
    crate::{Agent, AgentId},
    moonkit_time::UnixMillis,
    serde::{Deserialize, Serialize},
    std::borrow::Cow,
};

/// The most characters of a text that a [`Talk`](crate::Talk) keeps.
const KEPT: usize = 280;

/// The start of `text` that is kept, and whether there is more.
pub(crate) fn start(text: &str) -> (&str, bool) {
    match text.char_indices().nth(KEPT) {
        Some((end, _)) => (text[..end].trim_end(), true),
        None => (text, false),
    }
}

/// Names one message, the same each time its log is read, so that one read
/// twice counts once.
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct MessageId(pub String);

const BETWEEN: &str = "msg/";

impl MessageId {
    /// The id of one log's copy of a message between sessions: `own` in that
    /// log, and `shared` in both. Who sends a message picks the shared one, so
    /// it alone does not say that two copies are one message.
    pub(crate) fn between(own: &str, shared: &str) -> Self {
        Self(format!("{BETWEEN}{own}#{shared}"))
    }

    /// The id the other log's copy has too.
    pub(crate) fn shared(&self) -> Option<&str> {
        let (_, shared) = self.0.strip_prefix(BETWEEN)?.split_once('#')?;
        Some(shared)
    }
}

/// One thing said or done between two parties. A log names them by an
/// [`Address`]; a [`Transcript`](crate::Transcript) says who that is.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Message<P = Party> {
    pub id: MessageId,
    pub at: UnixMillis,
    pub from: P,
    pub to: P,
    pub kind: Kind,
    pub words: Words,
}

/// Who a message is from or to.
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum Party {
    /// The person.
    User,
    Agent(AgentId),
    /// A thing agents work on together.
    Shared(Shared),
    /// A sub-agent whose own id is not known yet, by the call that asked for
    /// it.
    Call(String),
    /// Someone the logs name but do not hold, such as a chat on another
    /// computer: what it is called there.
    Unknown(String),
}

/// How a log names a party.
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum Address {
    User,
    Agent(AgentId),
    /// The sub-agent a tool call of Claude Code started.
    Call(String),
    /// A Codex sub-agent, by its path under the session it belongs to.
    Path {
        session: AgentId,
        path: String,
    },
    /// The name a session gave itself.
    Name(String),
    /// The chat that was started in this folder.
    Folder(String),
    /// The chat in this terminal pane.
    Pane(String),
    /// The chat whose brief begins with this line.
    Brief(String),
    Shared(Shared),
}

/// A thing agents work on together.
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum Shared {
    /// A diagram board, by name.
    Board(String),
    /// What agents remember of a project.
    Memory,
    /// Locks on files.
    Locks,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum Kind {
    /// The person asks a chat.
    Prompt,
    /// A chat's last words of a turn.
    Reply,
    /// An agent asks a sub-agent.
    Task,
    /// What was asked, answered.
    Answer,
    /// An agent asks the person.
    Question,
    /// Words whose log does not say which of the others they are.
    Message,
    /// Leave to use a tool.
    Permission(Approval),
    /// A plan, before it is carried out.
    Plan(Approval),
    /// A turn or a sub-agent is stopped.
    Stop,
    /// A sub-agent ended with an error.
    Failure,
    /// A chat starts another.
    Start,
    /// A chat tells the one that started it how it went.
    Report,
    /// A chat types into another's terminal.
    Typed,
    /// A chat carries on from another.
    Continued,
    /// An agent looks at or changes a shared thing.
    Shared(Access),
    /// An agent is woken by a command of its own. From and to are that agent.
    Woken,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Approval {
    Asked,
    Given,
    Refused,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Access {
    Read,
    Changed,
}

/// What kinds are shown and hidden together by.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum Group {
    Talk,
    Control,
    Chats,
    Shared,
    /// An agent's own business, with no other party.
    Own,
}

impl Kind {
    pub fn group(self) -> Group {
        match self {
            Self::Prompt
            | Self::Reply
            | Self::Task
            | Self::Answer
            | Self::Question
            | Self::Message => Group::Talk,
            Self::Permission(_) | Self::Plan(_) | Self::Stop | Self::Failure => Group::Control,
            Self::Start | Self::Report | Self::Typed | Self::Continued => Group::Chats,
            Self::Shared(_) => Group::Shared,
            Self::Woken => Group::Own,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Words {
    Said(Excerpt),
    /// There were words, and the log keeps them encrypted.
    Sealed,
    /// There were none, or the log does not give them.
    Silent,
}

impl Words {
    /// All of `text`, or [`Words::Silent`] when it is blank. A
    /// [`Talk`](crate::Talk) keeps only the start of it.
    pub fn new(text: &str) -> Self {
        let text = text.trim();
        if text.is_empty() {
            return Self::Silent;
        }
        Self::Said(Excerpt {
            text: text.to_owned(),
            cut: false,
        })
    }

    /// These words, as short as they are kept.
    pub(crate) fn shortened(self) -> Self {
        let Self::Said(excerpt) = self else {
            return self;
        };
        let (text, cut) = start(&excerpt.text);
        Self::Said(Excerpt {
            text: text.to_owned(),
            cut: cut || excerpt.cut,
        })
    }

    fn redact(&mut self, hide: &mut impl for<'a> FnMut(&'a str) -> Cow<'a, str>) {
        let Self::Said(excerpt) = self else {
            return;
        };
        replace(&mut excerpt.text, hide);
        if excerpt.text.trim().is_empty() {
            *self = Self::Silent;
        }
    }

    pub(crate) fn first_line(&self) -> Option<&str> {
        match self {
            Self::Said(excerpt) => excerpt.text.lines().next().map(str::trim),
            Self::Sealed | Self::Silent => None,
        }
    }
}

/// What was said, or the start of it.
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct Excerpt {
    pub text: String,
    /// The log holds more.
    pub cut: bool,
}

/// What a line of a log, or an app that knows better, tells a
/// [`Talk`](crate::Talk).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum Event {
    Agent(Agent),
    Message(Message<Address>),
    /// Who an address is. It counts for the messages before it too.
    Found {
        address: Address,
        agent: AgentId,
    },
}

impl Event {
    /// Puts each text in the event through `hide`, which answers it without
    /// its secrets: the words, and the names, folders and first lines of
    /// briefs that say who is meant. Ids are left as they are.
    ///
    /// Do this before the event is pushed, while its texts are whole: a
    /// [`Talk`](crate::Talk) shortens them, and half a secret is hard to know.
    /// Use the same `hide` for every log, since folders and briefs are
    /// compared to find who a message is for.
    ///
    /// ```
    /// use moonkit_agent_talk::{App, Reader};
    ///
    /// let mut reader = Reader::new(App::Claude);
    /// for mut event in reader.line(b"{}") {
    ///     event.redact(|text| text.replace("hunter2", "…").into());
    /// }
    /// ```
    pub fn redact(&mut self, mut hide: impl for<'a> FnMut(&'a str) -> Cow<'a, str>) {
        match self {
            Self::Agent(agent) => {
                for text in [&mut agent.name, &mut agent.folder].into_iter().flatten() {
                    replace(text, &mut hide);
                }
            },
            Self::Message(message) => {
                for address in [&mut message.from, &mut message.to] {
                    address.redact(&mut hide);
                }
                message.words.redact(&mut hide);
            },
            Self::Found { address, .. } => address.redact(&mut hide),
        }
    }
}

impl Address {
    fn redact(&mut self, hide: &mut impl for<'a> FnMut(&'a str) -> Cow<'a, str>) {
        match self {
            Self::Path { path: text, .. }
            | Self::Name(text)
            | Self::Folder(text)
            | Self::Pane(text)
            | Self::Brief(text)
            | Self::Shared(Shared::Board(text)) => replace(text, hide),
            Self::User
            | Self::Agent(_)
            | Self::Call(_)
            | Self::Shared(Shared::Memory | Shared::Locks) => {},
        }
    }

    /// A brief is known by its first line as its prompt keeps it. The others
    /// stay whole, so that no two become one.
    pub(crate) fn shortened(self) -> Self {
        let Self::Brief(line) = &self else {
            return self;
        };
        Self::Brief(start(line.trim()).0.to_owned())
    }
}

fn replace(text: &mut String, hide: &mut impl for<'a> FnMut(&'a str) -> Cow<'a, str>) {
    let hidden = hide(text);
    // Borrowed does not mean unchanged: it may be a part, or other words.
    if hidden != text.as_str() {
        *text = hidden.into_owned();
    }
}
