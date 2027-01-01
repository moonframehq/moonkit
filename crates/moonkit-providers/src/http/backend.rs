//! Authenticated request variants. Setup owns login, consent and refresh.
//! No provider is selected by guessing from an alias or endpoint hostname.
use {
    super::{Endpoint, Protocol},
    crate::{Error, Result},
    reqwest::{RequestBuilder, header::HeaderValue},
};

#[derive(Clone, Default)]
pub(super) enum Backend {
    #[default]
    Compatible,
    Copilot(CopilotApi),
    Codex(Option<HeaderValue>),
    Kimi(HeaderValue),
    Mistral(std::sync::Arc<super::mistral::Pacing>),
    NearAi,
    Ollama,
    Zen,
}

#[derive(Clone, Copy)]
pub(super) enum CopilotApi {
    Individual,
    Enterprise,
}

impl CopilotApi {
    // Match Moltis after the host has verified and pinned the grant. This
    // choice only controls request framing, never authorization or routing.
    pub(super) fn at(base: &reqwest::Url) -> Self {
        match base.host_str() {
            Some("api.githubcopilot.com" | "api.individual.githubcopilot.com") => Self::Individual,
            Some(host) if host == "githubcopilot.com" || host.ends_with(".githubcopilot.com") => {
                Self::Enterprise
            },
            _ => Self::Individual,
        }
    }
}

fn sensitive(value: &str) -> Result<HeaderValue> {
    if value.trim().is_empty() {
        return Err(Error::InvalidCredential);
    }
    let mut value = HeaderValue::from_str(value).map_err(|_| Error::InvalidCredential)?;
    value.set_sensitive(true);
    Ok(value)
}

impl Endpoint {
    /// Use the stream-only Copilot enterprise proxy with the approved
    /// endpoint and exchanged token supplied by the host.
    #[must_use]
    pub fn with_copilot_enterprise(mut self) -> Self {
        self.backend = Backend::Copilot(CopilotApi::Enterprise);
        self
    }

    /// Attach the account from a verified Codex grant at this URL. Requires
    /// the matching access token as the endpoint's credential.
    pub fn with_codex_account(mut self, account: &str) -> Result<Self> {
        self.backend = Backend::Codex(Some(sensitive(account)?));
        self.protocol = Protocol::Responses;
        Ok(self)
    }

    /// Supply the device ID used in the Kimi OAuth flow. Leave unset for
    /// API keys, which must not be sent with OAuth client headers.
    pub fn with_kimi_device_id(mut self, device_id: &str) -> Result<Self> {
        self.backend = Backend::Kimi(sensitive(device_id)?);
        Ok(self)
    }
}

impl Backend {
    pub(super) fn stream_only(&self) -> bool {
        matches!(self, Self::Codex(_) | Self::Copilot(CopilotApi::Enterprise))
    }

    pub(super) fn headers(&self, request: RequestBuilder) -> moonkit_llm::Result<RequestBuilder> {
        Ok(match self {
            Self::Codex(account) => {
                let account = account.as_ref().ok_or(moonkit_llm::Error::Authentication)?;
                request
                    .header("chatgpt-account-id", account)
                    .header("OpenAI-Beta", "responses=experimental")
                    .header("originator", "pi")
            },
            Self::Copilot(_) => request
                .header("Editor-Version", "vscode/1.96.2")
                .header("User-Agent", "GitHubCopilotChat/0.26.7"),
            Self::Kimi(device) => request
                .header("X-Msh-Platform", "web")
                .header("X-Msh-Version", "1.0.0")
                .header("X-Msh-Device-Name", "moltis")
                .header("X-Msh-Device-Model", "cli")
                .header("X-Msh-Os-Version", std::env::consts::OS)
                .header("X-Msh-Device-Id", device),
            Self::Compatible | Self::Mistral(_) | Self::NearAi | Self::Ollama | Self::Zen => {
                request
            },
        })
    }
}

#[test]
fn only_pinned_copilot_domains_select_enterprise_framing() -> Result<()> {
    for (root, stream_only) in [
        ("https://api.githubcopilot.com", false),
        ("https://api.individual.githubcopilot.com", false),
        ("https://api.enterprise.githubcopilot.com", true),
        ("https://proxy.business.githubcopilot.com", true),
        ("https://githubcopilot.com.example.invalid", false),
    ] {
        let endpoint = Endpoint::new("alias", root, Some("fixture"))?;
        assert!(!endpoint.backend.stream_only());
        let preset = endpoint.with_preset("github-copilot");
        assert_eq!(preset.backend.stream_only(), stream_only, "{root}");
    }
    Ok(())
}
