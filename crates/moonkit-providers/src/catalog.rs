use {
    crate::{ContextWindowFallbackScope, DiscoveredModel, ModelCapabilities},
    serde_json::Value,
    std::collections::HashSet,
};
#[derive(Clone, Copy)]
struct ModelCatalogEntry {
    id: &'static str,
    display_name: &'static str,
}

impl ModelCatalogEntry {
    const fn new(id: &'static str, display_name: &'static str) -> Self {
        Self { id, display_name }
    }
}

const DEFAULT_OPENAI_MODELS: &[ModelCatalogEntry] = &[
    ModelCatalogEntry::new("gpt-6.2-sol", "GPT-6.2 Sol"),
    ModelCatalogEntry::new("gpt-6.2-astra", "GPT-6.2 Astra"),
    ModelCatalogEntry::new("gpt-6-luna", "GPT-6 Luna"),
    ModelCatalogEntry::new("gpt-5.6-sol", "GPT-5.6 Sol"),
    ModelCatalogEntry::new("gpt-5.6-terra", "GPT-5.6 Terra"),
    ModelCatalogEntry::new("gpt-5.6-luna", "GPT-5.6 Luna"),
    ModelCatalogEntry::new("gpt-5.2", "GPT-5.2"),
    ModelCatalogEntry::new("gpt-5.2-chat-latest", "GPT-5.2 Chat Latest"),
    ModelCatalogEntry::new("gpt-5-mini", "GPT-5 Mini"),
];

#[must_use]
pub fn default_model_catalog() -> Vec<DiscoveredModel> {
    DEFAULT_OPENAI_MODELS
        .iter()
        .map(|entry| {
            DiscoveredModel::new(entry.id, entry.display_name)
                .with_recommended(is_recommended_openai_model(entry.id))
        })
        .collect()
}

fn title_case_chunk(chunk: &str) -> String {
    if chunk.is_empty() {
        return String::new();
    }
    let mut chars = chunk.chars();
    match chars.next() {
        Some(first) => {
            let mut out = String::new();
            out.push(first.to_ascii_uppercase());
            out.push_str(chars.as_str());
            out
        },
        None => String::new(),
    }
}

fn format_gpt_display_name(model_id: &str) -> String {
    let Some(rest) = model_id.strip_prefix("gpt-") else {
        return model_id.to_string();
    };
    let mut parts = rest.split('-');
    let Some(base) = parts.next() else {
        return "GPT".to_string();
    };
    let mut out = format!("GPT-{base}");
    for part in parts {
        out.push(' ');
        out.push_str(&title_case_chunk(part));
    }
    out
}

fn format_chatgpt_display_name(model_id: &str) -> String {
    let Some(rest) = model_id.strip_prefix("chatgpt-") else {
        return model_id.to_string();
    };
    let mut parts = rest.split('-');
    let Some(base) = parts.next() else {
        return "ChatGPT".to_string();
    };
    let mut out = format!("ChatGPT-{base}");
    for part in parts {
        out.push(' ');
        out.push_str(&title_case_chunk(part));
    }
    out
}

fn formatted_model_name(model_id: &str) -> String {
    if model_id.starts_with("gpt-") {
        return format_gpt_display_name(model_id);
    }
    if model_id.starts_with("chatgpt-") {
        return format_chatgpt_display_name(model_id);
    }
    model_id.to_string()
}

fn normalize_display_name(model_id: &str, display_name: Option<&str>) -> String {
    let normalized = display_name
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(model_id);
    if normalized == model_id {
        return formatted_model_name(model_id);
    }
    normalized.to_string()
}

fn is_likely_model_id(model_id: &str) -> bool {
    if model_id.is_empty()
        || model_id.contains(crate::model_id::MODEL_ID_NAMESPACE_SEP)
        || model_id.len() > 160
    {
        return false;
    }
    if model_id.chars().any(char::is_whitespace) {
        return false;
    }
    model_id
        .chars()
        .all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '-' | '_' | '.' | ':' | '/'))
}

/// Delegates to the shared [`crate::is_chat_capable_model`] for filtering
/// non-chat models during discovery.
fn is_chat_capable_model(model_id: &str) -> bool {
    crate::is_chat_capable_model(model_id)
}

// Read only advertised capabilities, never an endpoint, account or route.
// A partial list must retain the preset's context window. Unknown or
// malformed fields cannot be treated as evidence that a feature is off.
pub(crate) fn advertised_capabilities(
    entry: &Value,
    model_id: &str,
    scope: ContextWindowFallbackScope,
    context: Option<u32>,
) -> Option<ModelCapabilities> {
    let listed = |list: &Value, key: &str| {
        list.as_array()
            .filter(|items| {
                !items.is_empty()
                    && items
                        .iter()
                        .all(|item| item.as_str().is_some_and(|s| !s.trim().is_empty()))
            })
            .map(|items| items.iter().any(|item| item == key))
    };
    let caps = &entry["capabilities"];
    let supports = &caps["supports"];
    let tools = supports["tool_calls"]
        .as_bool()
        .or_else(|| caps["tools"].as_bool())
        .or_else(|| listed(&entry["supported_parameters"], "tools"));
    let vision = supports["vision"]
        .as_bool()
        .or_else(|| caps["image_input"]["supported"].as_bool())
        .or_else(|| caps["vision"].as_bool())
        .or_else(|| listed(&entry["input_modalities"], "image"))
        .or_else(|| listed(&entry["architecture"]["input_modalities"], "image"));
    let reasoning = caps["thinking"]["supported"]
        .as_bool()
        .or_else(|| caps["reasoning"].as_bool())
        .or_else(|| {
            listed(&entry["supported_parameters"], "reasoning").filter(|supported| *supported)
        });
    let context = context.filter(|n| *n != 0).or_else(|| {
        ["context_window", "context_length", "max_input_tokens"]
            .iter()
            .filter_map(|key| u32::try_from(entry[*key].as_u64()?).ok())
            .find(|n| *n != 0)
    });
    if context.is_none() && tools.is_none() && vision.is_none() && reasoning.is_none() {
        return None;
    }
    let inferred = ModelCapabilities::infer(model_id);
    Some(ModelCapabilities {
        tools: tools.unwrap_or(inferred.tools),
        vision: vision.unwrap_or(inferred.vision),
        reasoning: reasoning.unwrap_or(inferred.reasoning),
        context_window: context
            .or_else(|| crate::context_window_fallback_for_model(scope, model_id))
            .unwrap_or(inferred.context_window),
        ..inferred
    })
}

fn parse_model_entry(entry: &Value, scope: ContextWindowFallbackScope) -> Option<DiscoveredModel> {
    let obj = entry.as_object()?;
    let model_id = obj
        .get("id")
        .or_else(|| obj.get("slug"))
        .or_else(|| obj.get("model"))
        .and_then(Value::as_str)?;

    if !is_likely_model_id(model_id) {
        return None;
    }

    let display_name = obj
        .get("display_name")
        .or_else(|| obj.get("displayName"))
        .or_else(|| obj.get("name"))
        .or_else(|| obj.get("title"))
        .and_then(Value::as_str);

    let created_at = obj.get("created").and_then(Value::as_i64);
    let recommended = is_recommended_openai_model(model_id);
    let mut model = DiscoveredModel::new(model_id, normalize_display_name(model_id, display_name))
        .with_created_at(created_at)
        .with_recommended(recommended);
    model.capabilities = advertised_capabilities(entry, model_id, scope, None);

    Some(model)
}

/// Known OpenAI flagship model IDs (latest generation, no date suffix).
/// These are the models most users care about.
fn is_recommended_openai_model(model_id: &str) -> bool {
    matches!(
        model_id,
        "gpt-6.2-sol"
            | "gpt-6.2-astra"
            | "gpt-6-luna"
            | "gpt-5.6"
            | "gpt-5.6-sol"
            | "gpt-5.6-terra"
            | "gpt-5.6-luna"
            | "o4-mini"
            | "o3"
    )
}

fn collect_candidate_arrays<'a>(value: &'a Value, out: &mut Vec<&'a Value>) {
    match value {
        Value::Array(items) => out.extend(items),
        Value::Object(map) => {
            for key in ["models", "data", "items", "results", "available"] {
                if let Some(nested) = map.get(key) {
                    collect_candidate_arrays(nested, out);
                }
            }
        },
        Value::Null | Value::Bool(_) | Value::Number(_) | Value::String(_) => {},
    }
}

pub fn parse_models_payload(value: &Value) -> Vec<DiscoveredModel> {
    scoped_models(value, ContextWindowFallbackScope::Generic)
}

pub(crate) fn scoped_models(
    value: &Value,
    scope: ContextWindowFallbackScope,
) -> Vec<DiscoveredModel> {
    let mut candidates = Vec::new();
    collect_candidate_arrays(value, &mut candidates);

    let mut models = Vec::new();
    let mut seen = HashSet::new();
    for entry in candidates {
        if let Some(model) = parse_model_entry(entry, scope)
            && is_chat_capable_model(&model.id)
            && seen.insert(model.id.clone())
        {
            models.push(model);
        }
    }

    // Sort by created_at descending (newest first). Models without a
    // timestamp are placed after those with one, preserving relative order.
    models.sort_by(|a, b| match (a.created_at, b.created_at) {
        (Some(a_ts), Some(b_ts)) => b_ts.cmp(&a_ts), // newest first
        (Some(_), None) => std::cmp::Ordering::Less, // timestamp before no-timestamp
        (None, Some(_)) => std::cmp::Ordering::Greater,
        (None, None) => std::cmp::Ordering::Equal,
    });

    models
}
