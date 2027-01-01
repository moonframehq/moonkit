//! Request construction and response handling share one client per endpoint.
use std::{net::IpAddr, sync::Arc, time::Duration};

use {
    moonkit_llm::{CacheRetention, Error as Failure, ReasoningEffort, ToolMode, WireApi},
    reqwest::{
        Client, ClientBuilder, Method, RequestBuilder, Url,
        header::{AUTHORIZATION, HeaderValue},
    },
    secrecy08::{ExposeSecret, Secret},
};

use {
    crate::{Error, ModelCapabilities, Result},
    backend::Backend,
    policies::Policies,
};

// keep-sorted start
mod anthropic;
mod backend;
mod collect;
mod copilot;
mod discovery;
pub(super) mod image;
mod inference;
mod mistral;
mod nearai;
mod ollama;
mod policies;
pub(crate) mod replay;
mod request;
mod reuse;
#[cfg(any(feature = "provider-async-openai", feature = "provider-genai"))]
pub(super) mod sdk;
mod sse;
pub(crate) mod transport;
#[cfg(feature = "websocket")]
mod websocket;
// keep-sorted end

pub use reuse::Transport;

/// HTTP message and event format. URLs refer to the versioned API root.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[non_exhaustive]
pub enum Protocol {
    #[default]
    ChatCompletions,
    Responses,
    Anthropic,
}

impl From<WireApi> for Protocol {
    fn from(api: WireApi) -> Self {
        match api {
            WireApi::ChatCompletions => Self::ChatCompletions,
            WireApi::Responses => Self::Responses,
        }
    }
}

/// Reusable connection pool and credential scoped to one approved destination.
/// No environment credential discovery or redirects. The Mistral preset
/// handles two explicit rate-limit rejections before returning an error.
#[derive(Clone)]
pub struct Endpoint {
    client: Client,
    schemas: Arc<reuse::ToolSchemas>,
    provider: String,
    base: Url,
    preset: String,
    key: Option<Arc<Secret<String>>>,
    protocol: Protocol,
    policies: Policies,
    backend: Backend,
}

impl Endpoint {
    /// Use HTTPS or local HTTP. Pass an unprefixed token, if required.
    pub fn new(provider: &str, base_url: &str, api_key: Option<&str>) -> Result<Self> {
        Self::connect(provider, base_url, api_key, |base| {
            Ok((Self::default_client(base)?, Arc::default()))
        })
    }

    fn default_client(base: &Url) -> Result<Client> {
        let mut builder = Client::builder()
            .no_proxy()
            .connect_timeout(Duration::from_secs(15))
            .read_timeout(Duration::from_secs(120));
        if base.scheme() == "http" {
            // Only reachable for validated loopback. This fixed-origin client
            // cannot follow redirects, and trusts no TLS roots on this path.
            builder = builder.tls_certs_only([]);
            if base.host_str() == Some("localhost") {
                // Retain the Host header and port without trusting a DNS
                // answer to turn local plaintext into a remote request.
                builder = builder.resolve_to_addrs("localhost", &[
                    (std::net::Ipv4Addr::LOCALHOST, 0).into(),
                    (std::net::Ipv6Addr::LOCALHOST, 0).into(),
                ]);
            }
        }
        Self::build_client(builder)
    }

    fn build_client(builder: ClientBuilder) -> Result<Client> {
        Ok(builder
            .redirect(reqwest::redirect::Policy::none())
            .retry(reqwest::retry::never())
            .build()
            .map_err(transport::network)?)
    }

    /// Let the host inject its proxy, trust roots, timeouts and DNS policy.
    /// Redirects and implicit HTTP client retries are always disabled.
    pub fn with_client_builder(
        provider: &str,
        base_url: &str,
        api_key: Option<&str>,
        builder: ClientBuilder,
    ) -> Result<Self> {
        Self::connect(provider, base_url, api_key, |_| {
            Ok((Self::build_client(builder)?, Arc::default()))
        })
    }

    fn connect(
        provider: &str,
        base_url: &str,
        api_key: Option<&str>,
        resources: impl FnOnce(&Url) -> Result<(Client, Arc<reuse::ToolSchemas>)>,
    ) -> Result<Self> {
        let base = Url::parse(base_url.trim()).map_err(|_| Error::InvalidEndpoint)?;
        let host = base.host_str().ok_or(Error::InvalidEndpoint)?;
        let local = host == "localhost"
            || host
                .trim_matches(['[', ']'])
                .parse::<IpAddr>()
                .is_ok_and(|ip| ip.is_loopback());
        if !(base.scheme() == "https" || (base.scheme() == "http" && local))
            || !base.username().is_empty()
            || base.password().is_some()
            || base.query().is_some()
            || base.fragment().is_some()
        {
            return Err(Error::InvalidEndpoint);
        }
        let key = api_key.map(str::trim).filter(|k| !k.is_empty());
        if key.is_some_and(|key| HeaderValue::from_str(key).is_err()) {
            return Err(Error::InvalidCredential);
        }
        let (client, schemas) = resources(&base)?;
        Ok(Self {
            client,
            schemas,
            provider: provider.to_owned(),
            preset: "custom".into(),
            base,
            key: key.map(|k| Arc::new(Secret::new(k.to_owned()))),
            protocol: Protocol::default(),
            policies: Policies::DEFAULT,
            backend: Backend::Compatible,
        })
    }

    /// Select a wire format without changing the destination.
    #[must_use]
    pub fn with_protocol(mut self, protocol: Protocol) -> Self {
        self.protocol = protocol;
        self
    }

    /// Apply known provider quirks by built-in config ID, independent of
    /// user-chosen aliases. The Copilot preset distinguishes individual and
    /// enterprise behavior within the host-approved Copilot domain.
    #[must_use]
    pub fn with_preset(mut self, config_name: &str) -> Self {
        self.preset = config_name.into();
        self.policies = Policies::preset(config_name);
        self.backend = match config_name {
            "github-copilot" => Backend::Copilot(backend::CopilotApi::at(&self.base)),
            "mistral" => Backend::Mistral(Default::default()),
            "nearai" => Backend::NearAi,
            "ollama" => Backend::Ollama,
            "openai-codex" => {
                self.protocol = Protocol::Responses;
                Backend::Codex(None)
            },
            "opencode-zen" => Backend::Zen,
            "anthropic" => {
                self.protocol = Protocol::Anthropic;
                Backend::Compatible
            },
            _ => Backend::Compatible,
        };
        self
    }

    fn request(&self, method: Method, path: &str) -> moonkit_llm::Result<RequestBuilder> {
        if self.key.is_none()
            && matches!(
                self.backend,
                Backend::Codex(_) | Backend::Kimi(_) | Backend::Copilot(_)
            )
        {
            return Err(Failure::Authentication);
        }
        let root = self.base.as_str().trim_end_matches('/');
        let root = if matches!(self.backend, Backend::Ollama) && path.starts_with("api/") {
            root.strip_suffix("/v1").unwrap_or(root)
        } else {
            root
        };
        let req = self.client.request(method, format!("{root}/{path}"));
        let mut req = self.backend.headers(req)?;
        if self.protocol == Protocol::Anthropic {
            req = req.header("anthropic-version", "2023-06-01");
        }
        let Some(key) = &self.key else {
            return Ok(req);
        };
        let key = key.expose_secret();
        let (name, value) = match self.protocol {
            Protocol::Anthropic => ("x-api-key", HeaderValue::from_str(key)),
            Protocol::ChatCompletions | Protocol::Responses => (
                AUTHORIZATION.as_str(),
                HeaderValue::from_str(&format!("Bearer {key}")),
            ),
        };
        let mut value = value.map_err(|_| Failure::Authentication)?;
        value.set_sensitive(true);
        Ok(req.header(name, value))
    }

    /// Select a raw model ID, preserving slashes and provider-specific tags.
    #[must_use]
    pub fn model(&self, model_id: &str) -> Provider {
        let mut endpoint = self.clone();
        let mut capabilities = ModelCapabilities::infer(model_id);
        if matches!(self.backend, Backend::Zen) {
            let bare = crate::model_id::capability_model_id(model_id);
            endpoint.protocol = if bare.starts_with("gpt-") {
                Protocol::Responses
            } else if bare.starts_with("claude-") {
                Protocol::Anthropic
            } else {
                Protocol::ChatCompletions
            };
        }
        let scope = match self.backend {
            Backend::Copilot(_) => {
                capabilities.requires_responses_api =
                    crate::catalogs::copilot::requires_responses(model_id);
                crate::ContextWindowFallbackScope::GitHubCopilot
            },
            Backend::Codex(_) => crate::ContextWindowFallbackScope::OpenAiCodex,
            Backend::Compatible
            | Backend::Ollama
            | Backend::Kimi(_)
            | Backend::Mistral(_)
            | Backend::NearAi
            | Backend::Zen => crate::ContextWindowFallbackScope::Generic,
        };
        if let Some(context) = crate::context_window_fallback_for_model(scope, model_id) {
            capabilities.context_window = context;
        }
        Provider {
            scope: endpoint.scope(model_id, "native"),
            endpoint,
            channel: Channel::Sse,
            model: model_id.to_owned(),
            capabilities: self.policies,
            model_capabilities: capabilities,
            tool_mode_override: None,
            reasoning_effort: None,
            strict_tools_override: None,
            reasoning_content_override: None,
            cache_retention: CacheRetention::Short,
            probe_timeout: Duration::from_secs(30),
        }
    }
}

/// One model at one instance, implementing [moonkit_llm::LlmProvider].
#[derive(Clone)]
pub struct Provider {
    scope: String,
    endpoint: Endpoint,
    channel: Channel,
    model: String,
    capabilities: Policies,
    model_capabilities: ModelCapabilities,
    tool_mode_override: Option<ToolMode>,
    reasoning_effort: Option<ReasoningEffort>,
    strict_tools_override: Option<bool>,
    reasoning_content_override: Option<bool>,
    cache_retention: CacheRetention,
    probe_timeout: Duration,
}

impl Provider {
    /// Apply discovered metadata or per-instance overrides.
    #[must_use]
    pub fn with_capabilities(mut self, mut capabilities: ModelCapabilities) -> Self {
        // Live limits and host overrides cannot make a Responses-only Copilot
        // model accept Chat. Do not send a doomed first request.
        if matches!(self.endpoint.backend, Backend::Copilot(_)) {
            capabilities.requires_responses_api |=
                crate::catalogs::copilot::requires_responses(&self.model);
        }
        self.model_capabilities = capabilities;
        self
    }

    /// Request a reasoning budget mapped to the backend's supported levels.
    #[must_use]
    pub fn with_effort(mut self, effort: ReasoningEffort) -> Self {
        self.reasoning_effort = Some(effort);
        self
    }

    /// Set the runner's tool dispatch mode.
    #[must_use]
    pub fn with_tool_mode(mut self, mode: ToolMode) -> Self {
        self.tool_mode_override = Some(mode);
        self
    }

    /// Override strict schema conversion for Chat Completions and Responses.
    #[must_use]
    pub fn with_strict_tools(mut self, strict: bool) -> Self {
        self.strict_tools_override = Some(strict);
        self
    }

    /// Override reasoning replay on assistant tool messages.
    #[must_use]
    pub fn with_reasoning_content(mut self, required: bool) -> Self {
        self.reasoning_content_override = Some(required);
        self
    }

    /// Set the host-enforced probe timeout, for example for a local model
    /// that needs a longer cold start. Moltis uses a one-second minimum.
    #[must_use]
    pub fn with_probe_timeout(mut self, timeout: Duration) -> Self {
        self.probe_timeout = timeout.max(Duration::from_secs(1));
        self
    }

    /// Configure provider-specific prompt cache hints.
    #[must_use]
    pub fn with_cache_retention(mut self, retention: CacheRetention) -> Self {
        self.cache_retention = retention;
        self
    }
}

#[derive(Clone)]
enum Channel {
    Sse,
    #[cfg(feature = "websocket")]
    Socket(websocket::Pool),
}
