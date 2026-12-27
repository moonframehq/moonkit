use {
    moonkit_time::UnixMillis,
    serde::{Deserialize, Serialize},
    std::fmt,
};

/// The program an agent runs in.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum App {
    Claude,
    Codex,
}

/// Names one agent: the session's own id, and for a sub-agent of Claude Code
/// `<session>/agent-<id>`, as its log's place says.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct AgentId(pub String);

impl AgentId {
    pub(crate) fn claude_helper(session: &str, id: &str) -> Self {
        Self(format!("{session}/agent-{id}"))
    }
}

impl fmt::Display for AgentId {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.0)
    }
}

/// An agent, as far as is known. Pushed again, what is new is added to it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Agent {
    pub id: AgentId,
    pub app: App,
    /// What it is called: a chat's title, or what a sub-agent was started for.
    pub name: Option<String>,
    /// The agent that started it.
    pub parent: Option<AgentId>,
    /// The folder it works in.
    pub folder: Option<String>,
    /// When it was first heard of.
    pub since: Option<UnixMillis>,
}

impl Agent {
    pub fn new(id: AgentId, app: App) -> Self {
        Self {
            id,
            app,
            name: None,
            parent: None,
            folder: None,
            since: None,
        }
    }

    /// Takes what `newer` knows. The earliest `since` stays.
    pub(crate) fn learn(&mut self, newer: Self) {
        self.name = newer.name.or(self.name.take());
        self.parent = newer.parent.or(self.parent.take());
        self.folder = newer.folder.or(self.folder.take());
        self.since = match (self.since, newer.since) {
            (Some(one), Some(other)) => Some(one.min(other)),
            (one, other) => one.or(other),
        };
    }
}
