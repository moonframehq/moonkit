use std::{fmt, str::FromStr};

use serde::{Deserialize, Serialize};

use crate::{Error, Result};

/// A login identity, distinct from its transports. Serde and parsing accept
/// exact wire IDs only. Use [Catalog::lookup] at an app boundary.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(try_from = "String", into = "&'static str")]
#[non_exhaustive]
pub enum Agent {
    Antigravity,
    Augment,
    Claude,
    Codex,
    Copilot,
    FastAgent,
    Gemini,
    Kimi,
    Kiro,
    MinimaxCode,
    Muse,
    Omp,
    Openclaw,
    Opencode,
    Openhands,
    Pi,
    Stakpak,
}

impl Agent {
    /// Stable login identity used in saved data.
    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            Self::Antigravity => "antigravity",
            Self::Augment => "augment",
            Self::Claude => "claude",
            Self::Codex => "codex",
            Self::Copilot => "copilot",
            Self::FastAgent => "fast-agent",
            Self::Gemini => "gemini",
            Self::Kimi => "kimi",
            Self::Kiro => "kiro",
            Self::MinimaxCode => "minimax-code",
            Self::Muse => "muse",
            Self::Omp => "omp",
            Self::Openclaw => "openclaw",
            Self::Opencode => "opencode",
            Self::Openhands => "openhands",
            Self::Pi => "pi",
            Self::Stakpak => "stakpak",
        }
    }

    /// CLI name, which may differ from the ACP adapter.
    #[must_use]
    pub const fn program(self) -> &'static str {
        match self {
            Self::Antigravity => "agy",
            Self::Augment => "auggie",
            Self::FastAgent => "fast-agent-acp",
            Self::Kiro => "kiro-cli",
            Self::MinimaxCode => "mcode",
            Self::Claude
            | Self::Codex
            | Self::Copilot
            | Self::Gemini
            | Self::Kimi
            | Self::Muse
            | Self::Omp
            | Self::Opencode
            | Self::Pi
            | Self::Openclaw
            | Self::Openhands
            | Self::Stakpak => self.name(),
        }
    }

    /// Moltis transport IDs in management order. Only the first is ACP.
    #[must_use]
    pub fn moltis_kinds(self) -> &'static [&'static str] {
        match self {
            Self::Antigravity => &["acp-antigravity"],
            Self::Augment => &["acp-augment"],
            Self::Claude => &["acp-claude", "claude-code"],
            Self::Codex => &["acp-codex", "codex"],
            Self::Copilot => &["acp-copilot"],
            Self::FastAgent => &["acp-fast-agent"],
            Self::Gemini => &["acp-gemini"],
            Self::Kimi => &["acp-kimi"],
            Self::Kiro => &["acp-kiro"],
            Self::MinimaxCode => &["acp-minimax-code"],
            Self::Muse => &["acp-muse"],
            Self::Omp => &["acp-omp"],
            Self::Openclaw => &["acp-openclaw"],
            Self::Opencode => &["acp-opencode", "opencode"],
            Self::Openhands => &["acp-openhands"],
            Self::Pi => &["acp-pi", "pi-agent"],
            Self::Stakpak => &["acp-stakpak"],
        }
    }

    /// Resolve a Moltis transport at the wire boundary. Generic ACP has no owner.
    #[must_use]
    pub fn for_moltis_kind(kind: &str) -> Option<Self> {
        MOLTIS
            .iter()
            .copied()
            .find(|a| a.moltis_kinds().contains(&kind))
    }

    /// Sheprd updater identity, including display labels and CLI aliases.
    /// Never use this permissive lookup for RPC parameters.
    #[must_use]
    pub fn sheprd_identity(value: &str) -> Option<Self> {
        let key = value.trim();
        Catalog::Sheprd
            .entries()
            .find(|entry| {
                entry.agent().name().eq_ignore_ascii_case(key)
                    || entry.display_name().eq_ignore_ascii_case(key)
                    || entry
                        .aliases()
                        .iter()
                        .any(|alias| alias.eq_ignore_ascii_case(key))
            })
            .map(Entry::agent)
    }

    /// Sheprd terminal reporter aliases among catalog agents. Pass a bare
    /// program stem after the caller's launcher and extension handling.
    #[must_use]
    pub fn sheprd_reporter(stem: &str) -> Option<Self> {
        match stem.to_ascii_lowercase().as_str() {
            "agy" | "antigravity" | "antigravity-cli" => Some(Self::Antigravity),
            "claude" | "claude-code" => Some(Self::Claude),
            "codex" => Some(Self::Codex),
            "copilot" | "github-copilot" | "ghcs" => Some(Self::Copilot),
            "kimi" | "kimi-code" => Some(Self::Kimi),
            "omp" => Some(Self::Omp),
            "opencode" | "opencode2" | "open-code" => Some(Self::Opencode),
            "pi" | "pi-bolt" | "pig" => Some(Self::Pi),
            _ => None,
        }
    }
}

impl From<Agent> for &'static str {
    fn from(agent: Agent) -> Self {
        agent.name()
    }
}

impl fmt::Display for Agent {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.name())
    }
}

impl TryFrom<String> for Agent {
    type Error = Error;

    fn try_from(value: String) -> Result<Self> {
        Catalog::Moltis
            .lookup(&value)
            .map(Entry::agent)
            .ok_or(Error::UnknownAgent(value))
    }
}

impl FromStr for Agent {
    type Err = Error;

    fn from_str(value: &str) -> Result<Self> {
        Catalog::Moltis
            .lookup(value)
            .map(Entry::agent)
            .ok_or_else(|| Error::UnknownAgent(value.into()))
    }
}

use Agent::{
    Antigravity, Augment, Claude, Codex, Copilot, FastAgent, Gemini, Kimi, Kiro, MinimaxCode, Muse,
    Omp, Openclaw, Opencode, Openhands, Pi, Stakpak,
};

const SHEPRD: &[Agent] = &[
    Antigravity,
    Claude,
    Codex,
    Copilot,
    Gemini,
    Kimi,
    Muse,
    Omp,
    Opencode,
    Pi,
];
const MOLTIS: &[Agent] = &[
    Codex,
    Claude,
    Antigravity,
    Copilot,
    Gemini,
    Kimi,
    Muse,
    Omp,
    Opencode,
    Pi,
    Augment,
    Kiro,
    Openclaw,
    Openhands,
    MinimaxCode,
    Stakpak,
    FastAgent,
];

/// Consumer policy, independent of the machine running this library.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Catalog {
    /// Also used by Moonframe for ACP launches.
    Sheprd,
    /// Host management and gateway defaults.
    Moltis,
}

impl Catalog {
    /// Entries in the consumer's picker order.
    pub fn entries(self) -> impl ExactSizeIterator<Item = Entry> + Clone {
        let agents = match self {
            Self::Sheprd => SHEPRD,
            Self::Moltis => MOLTIS,
        };
        agents.iter().map(move |&agent| Entry {
            agent,
            catalog: self,
        })
    }

    /// Exact, case-sensitive ID lookup scoped to this consumer.
    #[must_use]
    pub fn lookup(self, id: &str) -> Option<Entry> {
        self.entries().find(|e| e.agent.name() == id)
    }

    /// Select a known identity only if offered in this catalog.
    #[must_use]
    pub fn entry(self, agent: Agent) -> Option<Entry> {
        self.entries().find(|e| e.agent == agent)
    }
}

/// An agent with its consumer policy. Only a catalog can construct one.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Entry {
    agent: Agent,
    catalog: Catalog,
}

impl Entry {
    /// Identity shared across consumers.
    #[must_use]
    pub fn agent(self) -> Agent {
        self.agent
    }

    /// Consumer whose defaults apply.
    #[must_use]
    pub fn catalog(self) -> Catalog {
        self.catalog
    }

    /// Picker label for the login identity.
    #[must_use]
    pub fn display_name(self) -> &'static str {
        match self.agent {
            Antigravity => "Antigravity",
            Augment => "Augment",
            Claude => "Claude",
            Codex => "Codex",
            Copilot if self.catalog == Catalog::Sheprd => "Copilot",
            Copilot => "GitHub Copilot",
            FastAgent => "fast-agent",
            Gemini => "Gemini",
            Kimi if self.catalog == Catalog::Sheprd => "Kimi Code",
            Kimi => "Kimi",
            Kiro => "Kiro",
            MinimaxCode => "MiniMax Code",
            Muse => "Muse Code",
            Omp => "OMP",
            Openclaw => "OpenClaw",
            Opencode => "OpenCode",
            Openhands => "OpenHands",
            Pi => "Pi",
            Stakpak => "Stakpak",
        }
    }

    /// Extra updater spellings beyond ID and label. Moltis only takes exact IDs.
    #[must_use]
    pub fn aliases(self) -> &'static [&'static str] {
        if self.catalog == Catalog::Moltis {
            return &[];
        }
        match self.agent {
            Antigravity => &["agy", "antigravity_cli", "antigravity-cli"],
            Claude => &["claude-code", "claude_code", "claude code"],
            Codex => &["codex-cli", "codex_cli"],
            Gemini => &["gemini-cli", "gemini_cli"],
            Kimi => &["kimi-cli", "kimi_cli"],
            Augment | Copilot | FastAgent | Kiro | MinimaxCode | Muse | Omp | Openclaw
            | Opencode | Openhands | Pi | Stakpak => &[],
        }
    }
}
