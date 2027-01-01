use crate::local::tool_grammar::*;

#[test]
fn empty_tools_returns_none() {
    assert!(build_tool_call_grammar(&[]).is_none());
}

#[test]
fn single_tool_grammar_contains_name() {
    let grammar = build_tool_call_grammar(&["exec"]).expect("should produce grammar");
    assert!(grammar.contains("root ::="));
    assert!(grammar.contains("tool-block"));
    assert!(grammar.contains("\\\"exec\\\""));
}

#[test]
fn multiple_tools_grammar_contains_all_names() {
    let grammar =
        build_tool_call_grammar(&["exec", "calc", "browser"]).expect("should produce grammar");
    assert!(grammar.contains("\\\"exec\\\""));
    assert!(grammar.contains("\\\"calc\\\""));
    assert!(grammar.contains("\\\"browser\\\""));
    // Names should be alternatives
    assert!(grammar.contains(" | "));
}

#[test]
fn grammar_has_json_value_rules() {
    let grammar = build_tool_call_grammar(&["test"]).expect("should produce grammar");
    assert!(grammar.contains("value ::="));
    assert!(grammar.contains("object ::="));
    assert!(grammar.contains("array ::="));
    assert!(grammar.contains("string ::="));
    assert!(grammar.contains("number ::="));
}

#[test]
fn grammar_has_fenced_block_format() {
    let grammar = build_tool_call_grammar(&["exec"]).expect("should produce grammar");
    assert!(grammar.contains("```tool_call"));
    assert!(grammar.contains("tool-json"));
}
