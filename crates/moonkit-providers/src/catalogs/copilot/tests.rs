use crate::catalogs::copilot::*;

#[test]
fn includes_current_copilot_model_ids() {
    for expected in [
        "gpt-5.6-luna",
        "gpt-5.6-sol",
        "gpt-5.6-terra",
        "claude-opus-4.8",
        "claude-sonnet-5",
        "gemini-3-flash-preview",
        "gemini-3.1-pro-preview",
        "mai-code-1-flash-picker",
        "kimi-k2.7-code",
    ] {
        assert!(
            COPILOT_MODELS.iter().any(|model| model.id == expected),
            "missing current Copilot model ID: {expected}"
        );
    }
}

#[test]
fn catalog_marks_responses_api_models_as_capability() {
    let catalog = default_model_catalog();
    let Some(luna) = catalog.iter().find(|model| model.id == "gpt-5.6-luna") else {
        panic!("missing gpt-5.6-luna model");
    };
    let Some(luna_capabilities) = luna.capabilities else {
        panic!("missing gpt-5.6-luna capabilities");
    };
    assert!(luna_capabilities.requires_responses_api);

    let Some(mini) = catalog.iter().find(|model| model.id == "gpt-5-mini") else {
        panic!("missing gpt-5-mini model");
    };
    let Some(mini_capabilities) = mini.capabilities else {
        panic!("missing gpt-5-mini capabilities");
    };
    assert!(!mini_capabilities.requires_responses_api);
}

#[test]
fn catalog_marks_copilot_extended_context_models_as_capability() {
    let catalog = default_model_catalog();
    let Some(opus) = catalog.iter().find(|model| model.id == "claude-opus-4.8") else {
        panic!("missing claude-opus-4.8 model");
    };
    let Some(opus_capabilities) = opus.capabilities else {
        panic!("missing claude-opus-4.8 capabilities");
    };
    assert_eq!(opus_capabilities.context_window, 1_000_000);

    let Some(haiku) = catalog.iter().find(|model| model.id == "claude-haiku-4.5") else {
        panic!("missing claude-haiku-4.5 model");
    };
    let Some(haiku_capabilities) = haiku.capabilities else {
        panic!("missing claude-haiku-4.5 capabilities");
    };
    assert_eq!(haiku_capabilities.context_window, 200_000);
}
