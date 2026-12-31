use crate::{
    Agent, Catalog, Entry,
    install::{CLAUDE_SPEC, CODEX_SPEC, PI_SPEC},
};

/// A fixed command split into an executable and literal arguments.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Command {
    /// Bare program name for the host to resolve.
    pub program: &'static str,
    /// Argument vector excluding `argv[0]`.
    pub args: &'static [&'static str],
}

/// Local executable requirements for the consumer's installed indicator.
/// A fetcher never counts as an installed adapter.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Programs {
    /// Sheprd accepts a native program or a direct ACP command.
    Any(&'static [&'static str]),
    /// Moltis checks the adapter and the CLI where distinct.
    All(&'static [&'static str]),
}

const CLAUDE_ACP: &str = "claude-agent-acp";
const CODEX_ACP: &str = "codex-acp";
const PI_ACP: &str = "pi-acp";

impl Entry {
    /// Direct ACP command, followed by any version-pinned fetch fallback.
    /// The caller owns consent for fetching and running packages.
    pub fn candidates(self) -> impl Iterator<Item = Command> {
        let agent = self.agent();
        let (program, fallback): (&str, Option<&'static [&'static str]>) = match agent {
            Agent::Claude => (CLAUDE_ACP, Some(&["-y", CLAUDE_SPEC])),
            Agent::Codex => (CODEX_ACP, Some(&["-y", CODEX_SPEC])),
            Agent::Pi => (PI_ACP, Some(&["-y", PI_SPEC])),
            Agent::Antigravity
            | Agent::Augment
            | Agent::Copilot
            | Agent::FastAgent
            | Agent::Gemini
            | Agent::Kimi
            | Agent::Kiro
            | Agent::MinimaxCode
            | Agent::Muse
            | Agent::Omp
            | Agent::Openclaw
            | Agent::Opencode
            | Agent::Openhands
            | Agent::Stakpak => (agent.program(), None),
        };
        let args: &[&str] = match agent {
            Agent::Claude | Agent::Codex | Agent::FastAgent | Agent::Pi => &[],
            Agent::Gemini if self.catalog() == Catalog::Moltis => &["--experimental-acp"],
            Agent::Augment | Agent::Copilot | Agent::Gemini => &["--acp"],
            Agent::Antigravity
            | Agent::Kimi
            | Agent::Kiro
            | Agent::MinimaxCode
            | Agent::Muse
            | Agent::Omp
            | Agent::Openclaw
            | Agent::Opencode
            | Agent::Openhands
            | Agent::Stakpak => &["acp"],
        };
        std::iter::once(Command { program, args }).chain(
            fallback
                .filter(|_| self.catalog() == Catalog::Sheprd)
                .map(|args| Command {
                    program: "npx",
                    args,
                }),
        )
    }

    /// Native program names in default order. Sheprd prefers native unless
    /// forced to use ACP. Moltis selects a transport explicitly.
    #[must_use]
    pub fn native_programs(self) -> &'static [&'static str] {
        match self.agent() {
            Agent::Claude => &[const { Agent::Claude.program() }],
            Agent::Codex => &[const { Agent::Codex.program() }],
            Agent::Pi if self.catalog() == Catalog::Sheprd => &["pi", "pi-bolt", "pig"],
            Agent::Pi => &[const { Agent::Pi.program() }],
            Agent::Opencode if self.catalog() == Catalog::Moltis => {
                &[const { Agent::Opencode.program() }]
            },
            Agent::Antigravity
            | Agent::Augment
            | Agent::Copilot
            | Agent::FastAgent
            | Agent::Gemini
            | Agent::Kimi
            | Agent::Kiro
            | Agent::MinimaxCode
            | Agent::Muse
            | Agent::Omp
            | Agent::Openclaw
            | Agent::Opencode
            | Agent::Openhands
            | Agent::Stakpak => &[],
        }
    }

    /// Local installation requirements, independent of the install recipe.
    #[must_use]
    pub fn programs(self) -> Programs {
        let names: &[&str] = match self.agent() {
            Agent::Claude => &[CLAUDE_ACP, const { Agent::Claude.program() }],
            Agent::Codex => &[CODEX_ACP, const { Agent::Codex.program() }],
            Agent::Pi if self.catalog() == Catalog::Sheprd => {
                &[PI_ACP, const { Agent::Pi.program() }, "pi-bolt", "pig"]
            },
            Agent::Pi => &[PI_ACP, const { Agent::Pi.program() }],
            Agent::Antigravity => &[const { Agent::Antigravity.program() }],
            Agent::Augment => &[const { Agent::Augment.program() }],
            Agent::Copilot => &[const { Agent::Copilot.program() }],
            Agent::FastAgent => &[const { Agent::FastAgent.program() }],
            Agent::Gemini => &[const { Agent::Gemini.program() }],
            Agent::Kimi => &[const { Agent::Kimi.program() }],
            Agent::Kiro => &[const { Agent::Kiro.program() }],
            Agent::MinimaxCode => &[const { Agent::MinimaxCode.program() }],
            Agent::Muse => &[const { Agent::Muse.program() }],
            Agent::Omp => &[const { Agent::Omp.program() }],
            Agent::Openclaw => &[const { Agent::Openclaw.program() }],
            Agent::Opencode => &[const { Agent::Opencode.program() }],
            Agent::Openhands => &[const { Agent::Openhands.program() }],
            Agent::Stakpak => &[const { Agent::Stakpak.program() }],
        };
        match self.catalog() {
            Catalog::Sheprd => Programs::Any(names),
            Catalog::Moltis => Programs::All(names),
        }
    }

    /// CLI the app probes for a version. Never probe an ACP adapter.
    #[must_use]
    pub fn version_program(self) -> Option<&'static str> {
        if self.catalog() == Catalog::Sheprd {
            return Some(self.agent().program());
        }
        match self.agent() {
            Agent::Claude
            | Agent::Codex
            | Agent::Copilot
            | Agent::Gemini
            | Agent::Kimi
            | Agent::Opencode
            | Agent::Pi => Some(self.agent().program()),
            Agent::Antigravity
            | Agent::Augment
            | Agent::FastAgent
            | Agent::Kiro
            | Agent::MinimaxCode
            | Agent::Muse
            | Agent::Omp
            | Agent::Openclaw
            | Agent::Openhands
            | Agent::Stakpak => None,
        }
    }
}
