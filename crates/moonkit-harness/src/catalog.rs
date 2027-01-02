//! Host-owned lazy catalog. Only immutable registrations are shared.
//! Neither model arguments nor schema extensions can assign provenance.
use {
    crate::{Error, Result},
    serde_json::{Value, json},
    std::{collections::BTreeMap, sync::Arc},
};

/// Minimum trust required for discovery, activation and use. Only explicitly
/// reviewed builtins are eligible for a public request.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ToolAudience {
    Public,
    Trusted,
}

/// Private execution identity assigned by the host at registration.
#[derive(Clone, Debug, Eq, PartialEq, serde::Serialize, serde::Deserialize)]
#[non_exhaustive]
pub enum ToolSource {
    /// Bare schemas in [crate::Turn::tools] carry no provenance.
    Unspecified,
    Builtin,
    Mcp {
        server: String,
    },
    Wasm {
        component_hash: [u8; 32],
    },
}

type Parameters = Arc<dyn Fn() -> Result<Value> + Send + Sync>;

#[derive(Clone)]
pub(super) struct Entry {
    schema: Arc<Value>,
    pub source: ToolSource,
    pub audience: ToolAudience,
    parameters: Option<Parameters>,
}

impl Entry {
    pub fn description(&self) -> &str {
        self.schema["description"].as_str().unwrap_or_default()
    }

    pub fn schema(&self) -> Result<Value> {
        let mut schema = (*self.schema).clone();
        if let Some(parameters) = &self.parameters {
            let current = parameters().map_err(|error| match error {
                Error::Cancelled | Error::Timeout => error,
                Error::Blocked(_)
                | Error::HostBlocked(_)
                | Error::Interrupted(_)
                | Error::IterationLimit(_)
                | Error::InvalidTools(_)
                | Error::State(_)
                | Error::Uncertain { .. }
                | Error::VisionUnsupported
                | Error::Provider(_) => Error::InvalidTools("tool schema unavailable".into()),
            })?;
            if !current.is_object() {
                return Err(Error::InvalidTools("invalid dynamic parameters".into()));
            }
            schema["parameters"] = current;
        }
        Ok(schema)
    }
}

/// Reusable tool definitions for [crate::run_lazy]. A clone shares schema
/// data and resolvers but has its own membership. Each run starts with a
/// fresh activation set. Keep the host's execution bindings tied to the same
/// catalog for the duration of the run, including any child calls.
#[derive(Default, Clone)]
pub struct ToolCatalog {
    pub(super) entries: BTreeMap<String, Entry>,
}

impl ToolCatalog {
    /// Register a trusted-only tool. A duplicate or reserved name is an
    /// error and leaves the original binding untouched.
    pub fn register(&mut self, schema: Value, source: ToolSource) -> Result<()> {
        self.insert(schema, source, ToolAudience::Trusted)
    }

    /// Register a builtin reviewed for public use. Never decide to call
    /// this from an audience or source field in third-party JSON.
    pub fn register_public(&mut self, schema: Value) -> Result<()> {
        self.insert(schema, ToolSource::Builtin, ToolAudience::Public)
    }

    fn insert(&mut self, schema: Value, source: ToolSource, audience: ToolAudience) -> Result<()> {
        let name = tool_name(&schema)?;
        if name == "tool_search"
            || name != name.trim()
            || (name == "spawn_agent"
                && matches!(source, ToolSource::Mcp { .. } | ToolSource::Wasm { .. }))
        {
            return Err(Error::InvalidTools(format!(
                "invalid or reserved tool {name}"
            )));
        }
        if self.entries.contains_key(name) {
            return Err(Error::InvalidTools(format!("duplicate tool {name}")));
        }
        if let ToolSource::Mcp { server } = &source
            && server.trim().is_empty()
        {
            return Err(Error::InvalidTools("missing MCP server".into()));
        }
        let name = name.to_owned();
        let definition = normalize(schema);
        if !definition["parameters"].is_object() {
            return Err(Error::InvalidTools(format!(
                "invalid parameters for {name}"
            )));
        }
        self.entries.insert(name, Entry {
            schema: Arc::new(definition),
            source,
            audience,
            parameters: None,
        });
        Ok(())
    }

    /// Install a cheap, synchronous, side-effect-free parameter resolver.
    /// It runs on approved activation and when preparing a request showing
    /// this tool. It must be safe to share across concurrent turns. The
    /// schema sent to the model is frozen through validation and execution.
    pub fn set_parameters(
        &mut self,
        name: &str,
        resolve: impl Fn() -> Result<Value> + Send + Sync + 'static,
    ) -> Result<()> {
        let entry = self
            .entries
            .get_mut(name)
            .ok_or_else(|| Error::InvalidTools(format!("unknown tool {name}")))?;
        entry.parameters = Some(Arc::new(resolve));
        Ok(())
    }

    /// Narrow the catalog, e.g. to an approved set of MCP servers.
    pub fn retain(&mut self, mut allowed: impl FnMut(&str, &ToolSource) -> bool) {
        self.entries
            .retain(|name, entry| allowed(name, &entry.source));
    }

    /// Look up host-assigned provenance. Membership alone never authorizes execution.
    #[must_use]
    pub fn source(&self, name: &str) -> Option<&ToolSource> {
        self.entries.get(name).map(|entry| &entry.source)
    }

    /// Look up the minimum trust assigned at registration.
    #[must_use]
    pub fn audience(&self, name: &str) -> Option<ToolAudience> {
        self.entries.get(name).map(|entry| entry.audience)
    }

    pub(super) fn filtered(&self, audience: ToolAudience, subset: Option<&[String]>) -> Self {
        let entries = self
            .entries
            .iter()
            .filter(|(name, entry)| {
                !name.ends_with("_wasm")
                    && (audience == ToolAudience::Trusted || entry.audience == ToolAudience::Public)
                    && subset.is_none_or(|names| names.contains(name))
            })
            .map(|(name, entry)| (name.clone(), entry.clone()))
            .collect();
        Self { entries }
    }
}

pub(super) fn tool_name(schema: &Value) -> Result<&str> {
    schema.get("function").unwrap_or(schema)["name"]
        .as_str()
        .filter(|name| !name.trim().is_empty())
        .ok_or_else(|| Error::InvalidTools("missing name".into()))
}

// Only explicitly provider-facing fields may cross the wire.
pub(super) fn normalize(mut schema: Value) -> Value {
    let definition = match schema.get_mut("function") {
        Some(inner) => inner,
        None => &mut schema,
    };
    // The parameter tree can be much larger than the rest of the schema.
    // Move it once, without passing it through json! (which reserializes it).
    let parameters = definition
        .get_mut("parameters")
        .map(Value::take)
        .or_else(|| definition.get_mut("input_schema").map(Value::take))
        .unwrap_or_else(|| json!({"type":"object","properties":{}}));
    let mut tool = json!({
        "name": definition["name"],
        "description": definition["description"].as_str().unwrap_or_default()
    });
    tool["parameters"] = parameters;
    if let Some(strict) = definition["strict"].as_bool() {
        tool["strict"] = strict.into();
    }
    tool
}
