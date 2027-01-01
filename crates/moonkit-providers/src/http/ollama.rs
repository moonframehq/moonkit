#[derive(Debug, Default, serde::Deserialize)]
pub(super) struct OllamaShowResponse {
    #[serde(default)]
    pub(super) details: OllamaModelDetails,
    /// Ollama >= 0.5.x returns a list of model capabilities (e.g. `["tools"]`).
    #[serde(default)]
    pub(super) capabilities: Vec<String>,
}

#[derive(Debug, Clone, Default, serde::Deserialize)]
pub(super) struct OllamaModelDetails {
    family: Option<String>,
    #[serde(default)]
    families: Option<Vec<String>>,
}

/// Model families known to support native OpenAI-style tool calling in Ollama.
const OLLAMA_NATIVE_TOOL_FAMILIES: &[&str] = &[
    "llama3.1",
    "llama3.2",
    "llama3.3",
    "llama4",
    "qwen2.5",
    "qwen3",
    "mistral",
    "mixtral",
    "command-r",
    "firefunction",
    "hermes",
];

/// Determine whether an Ollama model supports native tool calling based on its
/// model name and family metadata from `/api/show`.
fn ollama_model_supports_native_tools(model_name: &str, details: &OllamaModelDetails) -> bool {
    let name_lower = model_name.to_ascii_lowercase();

    // Check all family strings from the model details.
    let families_iter = details
        .family
        .iter()
        .chain(details.families.iter().flatten());
    for family in families_iter {
        let fam_lower = family.to_ascii_lowercase();
        if OLLAMA_NATIVE_TOOL_FAMILIES
            .iter()
            .any(|known| fam_lower.contains(known))
        {
            return true;
        }
    }

    // Heuristic: check model name for known families.
    OLLAMA_NATIVE_TOOL_FAMILIES
        .iter()
        .any(|known| name_lower.contains(known))
}

/// Check if Ollama's `capabilities` list indicates native tool support.
///
/// Returns `Some(true)` if `"tools"` is present, `Some(false)` if capabilities
/// exist but don't include tools, and `None` if the list is empty (pre-0.5.x
/// Ollama versions that don't report capabilities).
fn ollama_capabilities_support_tools(capabilities: &[String]) -> Option<bool> {
    if capabilities.is_empty() {
        return None;
    }
    Some(capabilities.iter().any(|c| c == "tools"))
}

pub(super) fn models(value: &serde_json::Value) -> Vec<crate::DiscoveredModel> {
    let mut models = value["models"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|m| m["name"].as_str())
        .map(str::trim)
        .filter(|id| !id.is_empty())
        .map(|id| crate::DiscoveredModel::new(id, id))
        .collect::<Vec<_>>();
    models.sort_by(|a, b| a.id.cmp(&b.id));
    models.dedup_by(|a, b| a.id == b.id);
    models
}

pub(super) fn capabilities(
    id: &str,
    value: serde_json::Value,
) -> moonkit_llm::Result<crate::ModelCapabilities> {
    let context = value["model_info"]
        .as_object()
        .and_then(|obj| {
            obj.iter()
                .find_map(|(k, v)| k.ends_with(".context_length").then(|| v.as_u64()).flatten())
        })
        .and_then(|n| u32::try_from(n).ok());
    let show: OllamaShowResponse = serde_json::from_value(value)
        .map_err(|_| moonkit_llm::Error::Protocol("invalid Ollama metadata".into()))?;
    let mut inferred = crate::ModelCapabilities::infer(id);
    inferred.tools = ollama_capabilities_support_tools(&show.capabilities)
        .unwrap_or_else(|| ollama_model_supports_native_tools(id, &show.details));
    if !show.capabilities.is_empty() {
        inferred.vision = show.capabilities.iter().any(|cap| cap == "vision");
        inferred.reasoning = show.capabilities.iter().any(|cap| cap == "thinking");
    }
    if let Some(context) = context {
        inferred.context_window = context
    }
    Ok(inferred)
}
