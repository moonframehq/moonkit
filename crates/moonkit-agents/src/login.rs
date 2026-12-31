use crate::{Agent, Catalog, Command, Entry};

/// What the consumer expects after starting a sign-in command.
/// This describes existing behavior and grants no permission to send input.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Input {
    /// No pasted code expected.
    None,
    /// The app expects a pasted code.
    Code,
}

/// Ordered sign-in choices. The host owns interaction and credential storage.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum Method {
    /// Accepted environment variable names, in display order.
    ApiKey(&'static [&'static str]),
    /// A device approval command with no pasted input.
    Device(Command),
    /// The consumer's browser sign-in command and input expectation.
    OAuth(Command, Input),
}

impl Method {
    /// Wire identifier used by both management APIs.
    #[must_use]
    pub fn id(self) -> &'static str {
        match self {
            Self::ApiKey(_) => "api_key",
            Self::Device(_) => "device_auth",
            Self::OAuth(..) => "oauth",
        }
    }
}

impl Entry {
    /// Sign-in options in presentation order. Gemini on Sheprd is an
    /// interactive agent. Its command must never be treated as a safe stdin sink.
    #[must_use]
    pub fn methods(self) -> &'static [Method] {
        use Method::{ApiKey, Device, OAuth};
        const MULTI: Method = ApiKey(&["ANTHROPIC_API_KEY", "OPENAI_API_KEY", "GEMINI_API_KEY"]);
        match self.agent() {
            Agent::Antigravity => &[OAuth(
                Command {
                    program: const { Agent::Antigravity.program() },
                    args: &["acp", "--login"],
                },
                Input::None,
            )],
            Agent::Claude => &[
                OAuth(
                    Command {
                        program: const { Agent::Claude.program() },
                        args: &["auth", "login"],
                    },
                    Input::Code,
                ),
                ApiKey(&["ANTHROPIC_API_KEY"]),
            ],
            Agent::Codex => &[
                Device(Command {
                    program: const { Agent::Codex.program() },
                    args: &["login", "--device-auth"],
                }),
                ApiKey(&["OPENAI_API_KEY"]),
            ],
            Agent::Copilot => &[
                Device(Command {
                    program: const { Agent::Copilot.program() },
                    args: &["login"],
                }),
                ApiKey(&["GITHUB_TOKEN"]),
            ],
            Agent::Gemini if self.catalog() == Catalog::Sheprd => &[
                OAuth(
                    Command {
                        program: const { Agent::Gemini.program() },
                        args: &[],
                    },
                    Input::Code,
                ),
                ApiKey(&["GEMINI_API_KEY"]),
            ],
            Agent::Gemini => &[ApiKey(&["GEMINI_API_KEY"])],
            Agent::Kimi => &[
                Device(Command {
                    program: const { Agent::Kimi.program() },
                    args: &["login"],
                }),
                ApiKey(&["KIMI_API_KEY"]),
            ],
            Agent::Muse => &[
                OAuth(
                    Command {
                        program: const { Agent::Muse.program() },
                        args: &["login"],
                    },
                    Input::Code,
                ),
                ApiKey(&["MUSE_API_KEY"]),
            ],
            Agent::Opencode => &[
                MULTI,
                OAuth(
                    Command {
                        program: const { Agent::Opencode.program() },
                        args: &["auth", "login"],
                    },
                    Input::Code,
                ),
            ],
            Agent::Omp | Agent::Pi => &[MULTI],
            Agent::Augment
            | Agent::FastAgent
            | Agent::Kiro
            | Agent::MinimaxCode
            | Agent::Openclaw
            | Agent::Openhands
            | Agent::Stakpak => &[],
        }
    }

    /// Subscription listed for phone sign-in by Moltis.
    #[must_use]
    pub fn membership(self) -> Option<&'static str> {
        if self.catalog() != Catalog::Moltis {
            return None;
        }
        match self.agent() {
            Agent::Antigravity => Some("Google AI Pro/Ultra"),
            Agent::Claude => Some("Claude Pro/Max"),
            Agent::Codex => Some("ChatGPT Plus/Pro"),
            Agent::Copilot => Some("GitHub Copilot"),
            Agent::Kimi => Some("Kimi"),
            Agent::Muse => Some("Muse"),
            Agent::Augment
            | Agent::FastAgent
            | Agent::Gemini
            | Agent::Kiro
            | Agent::MinimaxCode
            | Agent::Openclaw
            | Agent::Omp
            | Agent::Opencode
            | Agent::Openhands
            | Agent::Pi
            | Agent::Stakpak => None,
        }
    }

    /// Guidance for a person at the host. This is display text, never an
    /// instruction for the app to execute or a headless sign-in option.
    #[must_use]
    pub fn login_hint(self) -> &'static str {
        match self.agent() {
            Agent::Antigravity => {
                "Use the standalone CLI and sign in to Google with `agy acp --login`."
            },
            Agent::Claude if self.catalog() == Catalog::Sheprd => {
                "Start `claude` and enter /login."
            },
            Agent::Claude => "Run `claude auth login` or supply an Anthropic API key.",
            Agent::Codex if self.catalog() == Catalog::Sheprd => "Sign in with `codex login`.",
            Agent::Codex => "Run `codex login --device-auth` or supply an OpenAI API key.",
            Agent::Copilot if self.catalog() == Catalog::Sheprd => {
                "Enter /login in `copilot`. For GitHub Enterprise, set GH_HOST and run `copilot login --host HOST`."
            },
            Agent::Copilot => "Run `copilot login` or supply a GitHub token with Copilot access.",
            Agent::Gemini => "Start `gemini` on the host to sign in with Google.",
            Agent::Kimi => "Sign in with `kimi login`.",
            Agent::Muse => "Sign in with `muse login`.",
            Agent::Omp => "Run `omp login` or supply a provider API key.",
            Agent::Opencode => "Choose a provider with `opencode auth login`.",
            Agent::Pi => "Enter /login in `pi` or supply a provider API key.",
            Agent::Augment => "Sign in with `auggie login`.",
            Agent::Kiro => "Sign in with `kiro-cli login`.",
            Agent::Openclaw => "Complete setup with `openclaw onboard`.",
            Agent::Openhands => "Choose a provider in `openhands`.",
            Agent::MinimaxCode => "Start `mcode` from @minimax-ai/code to sign in.",
            Agent::Stakpak => "Sign in with `stakpak login`.",
            Agent::FastAgent => "Set provider keys in fastagent.secrets.yaml.",
        }
    }
}
