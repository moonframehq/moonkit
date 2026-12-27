use {
    crate::{Agent, AgentId},
    moonkit_time::UnixMillis,
    serde::{Deserialize, Serialize},
};

/// The most characters of a message that are kept.
const KEPT: usize = 280;

/// Names one message, the same each time its log is read, so that one read
/// twice counts once.
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct MessageId(pub String);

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
    /// The start of `text`, or [`Words::Silent`] when it is blank.
    pub fn new(text: &str) -> Self {
        let text = text.trim();
        if text.is_empty() {
            return Self::Silent;
        }
        let end = text.char_indices().nth(KEPT).map(|(at, _)| at);
        Self::Said(Excerpt {
            text: text[..end.unwrap_or(text.len())].to_owned(),
            cut: end.is_some(),
        })
    }

    pub(crate) fn first_line(&self) -> Option<&str> {
        match self {
            Self::Said(excerpt) => excerpt.text.lines().next().map(str::trim),
            Self::Sealed | Self::Silent => None,
        }
    }
}

/// The start of what was said.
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
