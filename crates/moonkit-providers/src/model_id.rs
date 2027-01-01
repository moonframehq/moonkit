//! Model ID manipulation: namespacing, reasoning suffix parsing, raw ID extraction.

/// Separator between provider namespace and model ID.
pub(crate) const MODEL_ID_NAMESPACE_SEP: &str = "::";

/// Separator between a model ID and its reasoning effort suffix.
pub(crate) const REASONING_SUFFIX_SEP: char = '@';

/// Reasoning effort suffixes appended to model IDs.
///
/// Derived from [`ReasoningEffort::ALL`] — one entry per level.
pub(crate) const REASONING_SUFFIXES: &[(&str, moonkit_llm::ReasoningEffort)] = &[
    ("reasoning-minimal", moonkit_llm::ReasoningEffort::Minimal),
    ("reasoning-low", moonkit_llm::ReasoningEffort::Low),
    ("reasoning-medium", moonkit_llm::ReasoningEffort::Medium),
    ("reasoning-high", moonkit_llm::ReasoningEffort::High),
    ("reasoning-xhigh", moonkit_llm::ReasoningEffort::ExtraHigh),
    ("reasoning-max", moonkit_llm::ReasoningEffort::Max),
];

#[must_use]
pub fn namespaced_model_id(provider: &str, model_id: &str) -> String {
    if model_id.contains(MODEL_ID_NAMESPACE_SEP) {
        return model_id.to_string();
    }
    format!("{provider}{MODEL_ID_NAMESPACE_SEP}{model_id}")
}

/// Split a model ID into (base_id, optional reasoning effort).
///
/// Examples:
/// - `"anthropic::claude-opus-4-5@reasoning-high"` → `("anthropic::claude-opus-4-5", Some(High))`
/// - `"gpt-4o"` → `("gpt-4o", None)`
#[must_use]
pub fn split_reasoning_suffix(model_id: &str) -> (&str, Option<moonkit_llm::ReasoningEffort>) {
    if let Some((base, suffix)) = model_id.rsplit_once(REASONING_SUFFIX_SEP) {
        for &(tag, effort) in REASONING_SUFFIXES {
            if suffix == tag {
                return (base, Some(effort));
            }
        }
    }
    (model_id, None)
}

#[must_use]
pub fn raw_model_id(model_id: &str) -> &str {
    // Fast path: skip reasoning suffix parsing when no `@` is present.
    let base = if model_id.contains(REASONING_SUFFIX_SEP) {
        split_reasoning_suffix(model_id).0
    } else {
        model_id
    };
    base.rsplit_once(MODEL_ID_NAMESPACE_SEP)
        .map(|(_, raw)| raw)
        .unwrap_or(base)
}

#[must_use]
pub(crate) fn capability_model_id(model_id: &str) -> &str {
    let raw = raw_model_id(model_id).trim();
    raw.rsplit('/')
        .next()
        .filter(|id| !id.is_empty())
        .unwrap_or(raw)
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests;
