use crate::model_id::*;

#[test]
fn split_reasoning_suffix_parses_effort_levels() {
    use moonkit_llm::ReasoningEffort;
    assert_eq!(
        split_reasoning_suffix("anthropic::claude-opus-4-5@reasoning-high"),
        ("anthropic::claude-opus-4-5", Some(ReasoningEffort::High))
    );
    assert_eq!(
        split_reasoning_suffix("o3@reasoning-low"),
        ("o3", Some(ReasoningEffort::Low))
    );
    assert_eq!(
        split_reasoning_suffix("model@reasoning-minimal"),
        ("model", Some(ReasoningEffort::Minimal))
    );
    assert_eq!(
        split_reasoning_suffix("gpt-5@reasoning-xhigh"),
        ("gpt-5", Some(ReasoningEffort::ExtraHigh))
    );
    assert_eq!(
        split_reasoning_suffix("gpt-5.6-sol@reasoning-max"),
        ("gpt-5.6-sol", Some(ReasoningEffort::Max))
    );
    assert_eq!(split_reasoning_suffix("gpt-4o"), ("gpt-4o", None));
    assert_eq!(
        split_reasoning_suffix("model@unknown-suffix"),
        ("model@unknown-suffix", None)
    );
}

#[test]
fn reasoning_suffixes_covers_all_efforts() {
    use moonkit_llm::ReasoningEffort;
    for effort in ReasoningEffort::ALL {
        assert!(
            REASONING_SUFFIXES.iter().any(|(_, e)| e == effort),
            "REASONING_SUFFIXES missing entry for {:?}",
            effort
        );
    }
}

#[test]
fn raw_model_id_strips_reasoning_suffix() {
    assert_eq!(
        raw_model_id("anthropic::claude-opus-4-5@reasoning-high"),
        "claude-opus-4-5"
    );
    assert_eq!(raw_model_id("o3@reasoning-medium"), "o3");
    assert_eq!(
        raw_model_id("openai-codex::gpt-5.6-sol@reasoning-max"),
        "gpt-5.6-sol"
    );
    assert_eq!(raw_model_id("gpt-4o"), "gpt-4o");
}
