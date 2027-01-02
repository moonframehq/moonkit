//! Per-turn view of explicitly supplied tools. Activation never expands the
//! host allowlist. Freeze schemas for the entire batch before executing it.
use {
    crate::{
        Approval, Error, Host, Result, StateError, ToolAudience, ToolCatalog, ToolOutcome,
        ToolSource, Turn,
        catalog::{normalize, tool_name},
        clock::{Clock, wait},
    },
    moonkit_llm::{AgentToolControls, LlmProvider, ToolChoice, ToolMode, ToolRegistryMode},
    serde_json::{Value, json},
    std::{
        collections::{BTreeMap, BTreeSet, HashSet},
        sync::Arc,
    },
};

pub(super) enum Registry {
    Full(Arc<[Value]>),
    Lazy {
        catalog: ToolCatalog,
        active: BTreeSet<String>,
    },
}

/// What a run has activated so far. Keep each tool's provenance, so a name
/// that now belongs to another source needs a new approval.
#[derive(Clone, serde::Serialize, serde::Deserialize)]
pub(super) enum Visible {
    Full,
    Lazy(BTreeMap<String, ToolSource>),
}

// Only an approved, successful internal lookup can construct this token.
// Never infer activation from model-facing or hook-rewritten JSON.
#[derive(Clone, serde::Serialize, serde::Deserialize)]
pub(super) struct Activation {
    name: String,
    source: ToolSource,
}

pub(super) struct Discovery {
    pub outcome: ToolOutcome,
    pub activation: Option<Activation>,
}
impl Discovery {
    fn answer(value: Value) -> Self {
        Self {
            outcome: ToolOutcome::Success(value),
            activation: None,
        }
    }
}

const SEARCH: &str = "tool_search";

fn search_schema() -> Value {
    json!({"name":SEARCH,
        "description":"Search tool names and descriptions by query (up to 15 results), or use name to activate an exact match for the next iteration.",
        "parameters":{"type":"object","properties":{"query":{"type":"string"},"name":{"type":"string"}},"additionalProperties":false}})
}

pub(super) struct RequestTools {
    pub schemas: Arc<[Value]>,
    pub text: bool,
    pub vision: bool,
    pub controls: AgentToolControls,
}

impl RequestTools {
    pub fn find(&self, name: &str) -> Option<&Value> {
        self.schemas.iter().find(|schema| schema["name"] == name)
    }

    pub fn wire(&self) -> Vec<Value> {
        if self.text {
            return Vec::new();
        }
        self.schemas.to_vec()
    }
}

impl Registry {
    pub fn new(turn: &mut Turn, provided: Option<(&ToolCatalog, ToolAudience)>) -> Result<Self> {
        turn.controls.validate()?;
        let subset = turn.controls.active_tools.as_deref();
        if let Some((catalog, audience)) = provided {
            if !turn.tools.is_empty() {
                return Err(Error::InvalidTools(
                    "cannot combine a catalog with Turn::tools".into(),
                ));
            }
            return Ok(Self::Lazy {
                catalog: catalog.filtered(audience, subset),
                active: BTreeSet::new(),
            });
        }
        let mut available = Vec::new();
        let mut names = HashSet::new();
        let mut catalog = ToolCatalog::default();
        for schema in std::mem::take(&mut turn.tools) {
            let name = tool_name(&schema)?;
            if subset.is_some_and(|active| !active.iter().any(|n| n == name)) {
                continue;
            }
            if turn.registry_mode == ToolRegistryMode::Lazy {
                if !name.ends_with("_wasm") {
                    catalog.register(schema, ToolSource::Unspecified)?;
                }
                continue;
            }
            if !names.insert(name.to_owned()) {
                return Err(Error::InvalidTools(format!("duplicate tool {name}")));
            }
            available.push(normalize(schema));
        }
        Ok(match turn.registry_mode {
            ToolRegistryMode::Full => Self::Full(available.into()),
            ToolRegistryMode::Lazy => Self::Lazy {
                catalog,
                active: BTreeSet::new(),
            },
        })
    }

    pub fn visible(&self) -> Visible {
        let Self::Lazy { catalog, active } = self else {
            return Visible::Full;
        };
        Visible::Lazy(
            active
                .iter()
                .filter_map(|name| Some((name.clone(), catalog.source(name)?.clone())))
                .collect(),
        )
    }

    /// Show the saved tools again, as far as the supplied catalog still
    /// holds them. The model has to activate any other one again.
    pub fn restore(&mut self, saved: Visible) -> Result<(), StateError> {
        match (self, saved) {
            (Self::Full(_), Visible::Full) => Ok(()),
            (Self::Lazy { catalog, active }, Visible::Lazy(tools)) => {
                active.extend(
                    tools
                        .into_iter()
                        .filter(|(name, source)| catalog.source(name) == Some(source))
                        .map(|(name, _)| name),
                );
                Ok(())
            },
            (Self::Lazy { .. }, Visible::Full) => Err(StateError::RegistryMode {
                saved: ToolRegistryMode::Full,
            }),
            (Self::Full(_), Visible::Lazy(_)) => Err(StateError::RegistryMode {
                saved: ToolRegistryMode::Lazy,
            }),
        }
    }

    fn is_empty(&self) -> bool {
        match self {
            Self::Full(schemas) => schemas.is_empty(),
            Self::Lazy { catalog, .. } => catalog.entries.is_empty(),
        }
    }

    // An explicit host-selected tool is visible on the first request.
    // Subject it to the same exposure gate as name-based activation.
    pub async fn prepare(
        &mut self,
        turn: &Turn,
        host: &dyn Host,
        clock: Option<&Clock<'_>>,
    ) -> Result<()> {
        let (Self::Lazy { catalog, active }, Some(ToolChoice::Tool { name })) =
            (self, &turn.controls.tool_choice)
        else {
            return Ok(());
        };
        // A resumed run keeps the approval of a tool it already shows.
        if active.contains(name) {
            return Ok(());
        }
        if name == SEARCH || Self::mode(turn, turn.provider.as_ref()) == ToolMode::Off {
            return Ok(());
        }
        let entry = catalog
            .entries
            .get(name)
            .ok_or_else(|| Error::InvalidTools(format!("unavailable tool {name}")))?;
        let work = clock.map(Clock::work);
        let approval = host.approve_activation(name, &entry.source, entry.audience);
        if let Approval::Deny(reason) = wait(work.as_ref(), approval).await {
            return Err(Error::Blocked(reason));
        }
        active.insert(name.clone());
        Ok(())
    }

    fn mode(turn: &Turn, provider: &dyn LlmProvider) -> ToolMode {
        match (turn.tool_mode, provider.tool_mode()) {
            (_, Some(ToolMode::Off)) => ToolMode::Off,
            (ToolMode::Auto, Some(mode)) => mode,
            (mode, _) => mode,
        }
    }

    // Auto may use the text protocol for a text-only primary. A native
    // request must not silently lose its tools or switch protocols on failover.
    pub fn compatible(&self, turn: &Turn, provider: &dyn LlmProvider, strip: bool) -> Result<()> {
        let primary = Self::mode(turn, turn.provider.as_ref());
        if strip
            || self.is_empty()
            || primary == ToolMode::Off
            || turn.controls.tool_choice == Some(ToolChoice::None)
        {
            return Ok(());
        }
        let native = primary == ToolMode::Native
            || (primary == ToolMode::Auto && turn.provider.supports_tools());
        let mode = Self::mode(turn, provider);
        let text = mode == ToolMode::Text || !provider.supports_tools();
        if mode == ToolMode::Off || ((native || mode == ToolMode::Native) && text) {
            return Err(moonkit_llm::Error::UnsupportedTools {
                provider: provider.name().into(),
            }
            .into());
        }
        if text
            && matches!(
                turn.controls.tool_choice,
                Some(ToolChoice::Tool { .. } | ToolChoice::Any)
            )
        {
            return Err(moonkit_llm::Error::UnsupportedToolChoice {
                provider: provider.name().into(),
            }
            .into());
        }
        Ok(())
    }

    pub fn request(
        &self,
        turn: &Turn,
        provider: &dyn LlmProvider,
        strip: bool,
    ) -> Result<RequestTools> {
        let mut controls = turn.controls.clone();
        let mode = if Self::mode(turn, turn.provider.as_ref()) == ToolMode::Off {
            ToolMode::Off
        } else {
            Self::mode(turn, provider)
        };
        if strip {
            controls.tool_choice = Some(ToolChoice::None);
        }
        let disabled = mode == ToolMode::Off || controls.tool_choice == Some(ToolChoice::None);
        let schemas: Arc<[Value]> = if disabled || self.is_empty() {
            Arc::default()
        } else {
            match self {
                Self::Full(available) => Arc::clone(available),
                Self::Lazy { catalog, active } => {
                    let mut schemas = vec![search_schema()];
                    for name in active {
                        if let Some(entry) = catalog.entries.get(name) {
                            schemas.push(entry.schema()?);
                        }
                    }
                    schemas.sort_unstable_by(|a, b| a["name"].as_str().cmp(&b["name"].as_str()));
                    schemas.into()
                },
            }
        };
        match &controls.tool_choice {
            Some(ToolChoice::Any) if schemas.is_empty() => {
                return Err(Error::InvalidTools("no active tools".into()));
            },
            Some(ToolChoice::Tool { name }) if !schemas.iter().any(|s| s["name"] == *name) => {
                return Err(Error::InvalidTools(format!("unavailable tool {name}")));
            },
            _ => {},
        }
        let text = !schemas.is_empty()
            && (mode == ToolMode::Text || (mode == ToolMode::Auto && !provider.supports_tools()));
        if matches!(self, Self::Lazy { .. }) {
            controls.active_tools = Some(
                schemas
                    .iter()
                    .filter_map(|s| s["name"].as_str().map(str::to_owned))
                    .collect(),
            );
        }
        Ok(RequestTools {
            schemas,
            text,
            vision: provider.supports_vision(),
            controls,
        })
    }

    pub async fn authorize(&self, host: &dyn Host, name: &str, args: &Value) -> Approval {
        if let Self::Lazy { catalog, .. } = self
            && name == SEARCH
            && let Some(target) = args["name"].as_str()
            && let Some(entry) = catalog.entries.get(target)
        {
            return host
                .approve_activation(target, &entry.source, entry.audience)
                .await;
        }
        Approval::Allow
    }

    pub fn discover(&self, name: &str, args: &Value) -> Result<Option<Discovery>> {
        let Self::Lazy { catalog, .. } = self else {
            return Ok(None);
        };
        if name != SEARCH {
            return Ok(None);
        }
        if let Some(target) = args["name"].as_str() {
            let Some(entry) = catalog.entries.get(target) else {
                // Expose only aliases already present in visible MCP tool
                // names, never internal server IDs or component hashes.
                let aliases: BTreeSet<_> = catalog
                    .entries
                    .iter()
                    .filter_map(|(name, entry)| {
                        if !matches!(entry.source, ToolSource::Mcp { .. }) {
                            return None;
                        }
                        let (alias, _) = name.strip_prefix("mcp__")?.split_once("__")?;
                        (!alias.is_empty()).then_some(alias)
                    })
                    .collect();
                return Ok(Some(Discovery::answer(json!({
                    "activated":false,"name":target,"error":format!("unknown tool: {target}"),
                    "suggestions":search(catalog,target),"mcpServers":aliases,
                    "hint":"Skills are not tools. Search with query, then activate the exact tool name, e.g. mcp__<server>__<tool>."
                }))));
            };
            let mut schema = entry.schema()?;
            schema["activated"] = true.into();
            schema["hint"] = "Call this tool directly on the next iteration.".into();
            return Ok(Some(Discovery {
                outcome: ToolOutcome::Success(schema),
                activation: Some(Activation {
                    name: target.into(),
                    source: entry.source.clone(),
                }),
            }));
        }
        let Some(query) = args["query"].as_str() else {
            return Ok(Some(Discovery {
                outcome: ToolOutcome::Failure("Provide either name or query".into()),
                activation: None,
            }));
        };
        Ok(Some(Discovery::answer(
            json!({"results":search(catalog,query),"hint":"Activate with tool_search(name=...) before use."}),
        )))
    }

    pub fn activate(&mut self, activation: Activation) {
        // A saved lookup can name a tool that has since been replaced.
        if let Self::Lazy { catalog, active } = self
            && catalog.source(&activation.name) == Some(&activation.source)
        {
            active.insert(activation.name);
        }
    }
}

// Moltis ranks exact matches first, substrings next, then matching words
// in the name or description. Resolve ties by name, never registration order.
fn search(catalog: &ToolCatalog, query: &str) -> Vec<Value> {
    let query = query.to_lowercase();
    let mut results = Vec::new();
    for (name, entry) in &catalog.entries {
        let lower = name.to_lowercase();
        let desc = entry.description();
        let score = if lower == query {
            100
        } else if lower.contains(&query) {
            50
        } else {
            let description = desc.to_lowercase();
            query
                .split_whitespace()
                .filter(|w| lower.contains(w) || description.contains(w))
                .count()
                * 10
        };
        if score > 0 {
            results.push((std::cmp::Reverse(score), name, desc));
        }
    }
    results.sort_unstable();
    results
        .into_iter()
        .take(15)
        .map(|(_, name, description)| json!({"name":name,"description":description}))
        .collect()
}
