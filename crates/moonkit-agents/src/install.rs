use crate::{Agent, Catalog, Entry};

/// A package pinned to an exact release, without a registry-specific separator.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Package {
    /// Registry name including any scope.
    pub name: &'static str,
    /// Exact version, with no range or tag.
    pub version: &'static str,
}

// Keep the install recipe and the static npx argument on the same release.
macro_rules! adapter {
    ($package:ident, $spec:ident, $name:literal, $version:literal) => {
        const $package: Package = Package { name: $name, version: $version };
        pub(crate) const $spec: &str = concat!($name, "@", $version);
    };
}

adapter!(
    CLAUDE_ADAPTER,
    CLAUDE_SPEC,
    "@agentclientprotocol/claude-agent-acp",
    "0.115.0"
);
adapter!(
    CODEX_ADAPTER,
    CODEX_SPEC,
    "@agentclientprotocol/codex-acp",
    "2.13.0"
);
adapter!(PI_ADAPTER, PI_SPEC, "pi-acp", "0.0.35");

pub(crate) const CODEX_VERSION: &str = "0.174.0";

const CODEX: &[Package] = &[
    Package {
        name: "@openai/codex",
        version: CODEX_VERSION,
    },
    CODEX_ADAPTER,
];
const COPILOT: &[Package] = &[Package {
    name: "@github/copilot",
    version: "1.0.121",
}];
const GEMINI: &[Package] = &[Package {
    name: "@google/gemini-cli",
    version: "0.72.0",
}];
const PI: &[Package] = &[
    Package {
        name: "@mariozechner/pi-coding-agent",
        version: "0.73.1",
    },
    PI_ADAPTER,
];

/// How to handle npm before a required global install.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Npm {
    /// Use the existing npm and its default global prefix (Windows).
    System,
    /// Require npm up front, with the user's .local prefix.
    Local,
    /// If npm is missing, try [Binary::Node] first, then require npm.
    BootstrapLocal,
}

impl Npm {
    /// Fixed arguments for all npm packages, including adapters.
    /// Hosts append the Unix prefix where applicable and the exact package pins.
    pub const INSTALL_ARGS: &[&str] = &["install", "--ignore-scripts", "-g"];
}

/// ACP packages accompanying a native CLI. Use the user's .local prefix
/// and disable npm lifecycle scripts for both variants.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Adapter {
    /// Check for npm before installing the CLI. Adapter failure is fatal.
    Required(Package),
    /// Only try after the CLI, if npm already exists. Ignore adapter failure.
    BestEffort(Package),
}

/// Installation metadata. All npm installs are global with lifecycle scripts
/// disabled (--ignore-scripts), including optional adapters. Native downloads
/// are conditional on the named program being absent. Check the digest before
/// extraction. Installation, existing-program checks and consent are app work.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum Recipe {
    /// Install all packages in one npm invocation, in order.
    Npm {
        npm: Npm,
        packages: &'static [Package],
    },
    /// Reuse or install the binary, then handle the adapter even on reuse.
    Native {
        binary: Binary,
        adapter: Option<Adapter>,
    },
    /// Reuse uv or bootstrap [Binary::Uv], then install the exact Python tool.
    UvTool {
        python: &'static str,
        package: Package,
    },
}

/// Native releases used by the recipes, including prerequisites.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum Binary {
    Antigravity,
    Claude,
    Codex,
    Node,
    Opencode,
    Uv,
}

impl Binary {
    /// Program whose presence skips the corresponding download.
    #[must_use]
    pub fn program(self) -> &'static str {
        match self {
            Self::Antigravity => Agent::Antigravity.program(),
            Self::Claude => Agent::Claude.program(),
            Self::Codex => Agent::Codex.program(),
            Self::Node => "npm",
            Self::Opencode => Agent::Opencode.program(),
            Self::Uv => "uv",
        }
    }
}

impl Entry {
    /// Unix offer before checking local prerequisites and download support.
    #[must_use]
    pub fn unix_recipe(self) -> Option<Recipe> {
        let npm = match self.catalog() {
            Catalog::Sheprd => Npm::BootstrapLocal,
            Catalog::Moltis => Npm::Local,
        };
        Some(match self.agent() {
            Agent::Antigravity if self.catalog() == Catalog::Sheprd => Recipe::Native {
                binary: Binary::Antigravity,
                adapter: None,
            },
            Agent::Claude => Recipe::Native {
                binary: Binary::Claude,
                adapter: Some(match self.catalog() {
                    Catalog::Sheprd => Adapter::BestEffort(CLAUDE_ADAPTER),
                    Catalog::Moltis => Adapter::Required(CLAUDE_ADAPTER),
                }),
            },
            Agent::Codex if self.catalog() == Catalog::Sheprd => Recipe::Native {
                binary: Binary::Codex,
                adapter: Some(Adapter::BestEffort(CODEX_ADAPTER)),
            },
            Agent::Codex => Recipe::Npm {
                npm,
                packages: CODEX,
            },
            Agent::Copilot => Recipe::Npm {
                npm,
                packages: COPILOT,
            },
            Agent::Gemini => Recipe::Npm {
                npm,
                packages: GEMINI,
            },
            Agent::Pi => Recipe::Npm { npm, packages: PI },
            Agent::Opencode => Recipe::Native {
                binary: Binary::Opencode,
                adapter: None,
            },
            Agent::Kimi => Recipe::UvTool {
                python: "3.12",
                package: Package {
                    name: "kimi-cli",
                    version: "1.52.0",
                },
            },
            Agent::Antigravity
            | Agent::Augment
            | Agent::FastAgent
            | Agent::Kiro
            | Agent::MinimaxCode
            | Agent::Muse
            | Agent::Omp
            | Agent::Openclaw
            | Agent::Openhands
            | Agent::Stakpak => return None,
        })
    }

    /// Windows has only Sheprd's pinned npm installs.
    #[must_use]
    pub fn windows_recipe(self) -> Option<Recipe> {
        if self.catalog() == Catalog::Moltis {
            return None;
        }
        let packages = match self.agent() {
            Agent::Codex => CODEX,
            Agent::Copilot => COPILOT,
            Agent::Gemini => GEMINI,
            Agent::Pi => PI,
            Agent::Opencode => &[Package {
                name: "opencode-ai",
                version: "1.19.6",
            }],
            Agent::Antigravity
            | Agent::Augment
            | Agent::Claude
            | Agent::FastAgent
            | Agent::Kimi
            | Agent::Kiro
            | Agent::MinimaxCode
            | Agent::Muse
            | Agent::Omp
            | Agent::Openclaw
            | Agent::Openhands
            | Agent::Stakpak => return None,
        };
        Some(Recipe::Npm {
            npm: Npm::System,
            packages,
        })
    }
}
