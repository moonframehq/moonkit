use moonkit_agents::{Agent, Selection, select_agent};

#[test]
fn a_temporary_fallback_leaves_the_saved_choice_intact() {
    let saved = Some(Agent::Pi);
    assert_eq!(select_agent(saved, []), None);
    let away = select_agent(saved, [Agent::Claude, Agent::Codex]).unwrap();
    assert_eq!(away.agent(), Agent::Claude);
    assert_eq!(away.preferred(), None);
    let home = select_agent(saved, [Agent::Codex, Agent::Pi]).unwrap();
    assert_eq!(home.preferred(), saved);
    assert_eq!(home.agent(), Agent::Pi);
}

#[test]
fn first_available_is_a_preference_only_when_explicitly_chosen() {
    let available = ["custom-acp", "pi"];
    assert_eq!(
        select_agent(None, available),
        Some(Selection::Fallback("custom-acp"))
    );
    assert_eq!(
        select_agent(Some("custom-acp"), available),
        Some(Selection::Preferred("custom-acp"))
    );
}
