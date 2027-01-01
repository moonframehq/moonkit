use super::*;

// ── strip_xml_tag ──────────────────────────────────────────────

#[test]
fn strip_simple_thinking_tag() {
    let input = "Hello <thinking>internal thought</thinking> world";
    assert_eq!(strip_xml_tag(input, "thinking"), "Hello  world");
}

#[test]
fn strip_tag_with_attributes() {
    let input = "Start <thinking type=\"deep\">reasoning here</thinking> end";
    assert_eq!(strip_xml_tag(input, "thinking"), "Start  end");
}

#[test]
fn strip_multiple_tags() {
    let input = "<think>a</think>text<think>b</think>";
    assert_eq!(strip_xml_tag(input, "think"), "text");
}

#[test]
fn no_matching_tag_unchanged() {
    let input = "Hello world";
    assert_eq!(strip_xml_tag(input, "thinking"), "Hello world");
}

#[test]
fn unclosed_tag_strips_to_end() {
    let input = "Hello <thinking>unfinished";
    // No closing tag — everything from open tag to end is stripped.
    assert_eq!(strip_xml_tag(input, "thinking"), "Hello ");
}

#[test]
fn nested_content_preserved_outside() {
    let input = "before<reflection>some analysis</reflection>after";
    assert_eq!(strip_xml_tag(input, "reflection"), "beforeafter");
}

// ── strip_pipe_tag ─────────────────────────────────────────────

#[test]
fn strip_pipe_tag_basic() {
    let input = "Hello <|thinking|>internal<|/thinking|> world";
    assert_eq!(strip_pipe_tag(input, "thinking"), "Hello  world");
}

#[test]
fn strip_pipe_tag_no_close() {
    let input = "Hello <|thinking|>unfinished";
    assert_eq!(strip_pipe_tag(input, "thinking"), "Hello ");
}

// ── strip_standalone_pipe_tokens ───────────────────────────────

#[test]
fn strip_eot_tokens() {
    let input = "Hello world<|eot_id|>";
    assert_eq!(strip_standalone_pipe_tokens(input), "Hello world");
}

#[test]
fn strip_multiple_standalone_tokens() {
    let input = "<|begin_of_text|>Hello<|im_end|> world<|end|>";
    assert_eq!(strip_standalone_pipe_tokens(input), "Hello world");
}

// ── strip_reasoning_patterns ───────────────────────────────────

#[test]
fn strip_capitalized_thinking() {
    let input = "<Thinking>Let me reason about this...</Thinking>Here is my answer.";
    assert_eq!(strip_reasoning_patterns(input), "Here is my answer.");
}

// ── clean_response (integration) ───────────────────────────────

#[test]
fn clean_response_strips_all_tag_types() {
    let input = "<thinking>reasoning</thinking>Answer here<|eot_id|><|im_end|>";
    assert_eq!(clean_response(input), "Answer here");
}

#[test]
fn clean_response_preserves_normal_text() {
    let input = "This is a normal response with no tags.";
    assert_eq!(
        clean_response(input),
        "This is a normal response with no tags."
    );
}

#[test]
fn clean_response_trims_whitespace() {
    let input = "  <thinking>x</thinking>  Hello  ";
    assert_eq!(clean_response(input), "Hello");
}

#[test]
fn clean_response_complex_mixed() {
    let input = "<Thinking>Step 1: analyze</Thinking>\n\nThe answer is 42.<|end|>\n<reflection>Was I right?</reflection>";
    assert_eq!(clean_response(input), "The answer is 42.");
}

// ── recover_tool_calls_from_content ────────────────────────────

#[test]
fn recover_tool_call_from_function_call_block() {
    let input = r#"Some text <function_call>{"name": "exec", "arguments": {"command": "ls"}}</function_call> more text"#;
    let (cleaned, calls) = recover_tool_calls_from_content(input);
    assert_eq!(cleaned, "Some text  more text");
    assert_eq!(calls.len(), 1);
    assert_eq!(calls[0].name, "exec");
    assert_eq!(calls[0].arguments, serde_json::json!({"command": "ls"}));
}

#[test]
fn recover_tool_call_with_tool_key() {
    let input = r#"<tool_call>{"tool": "web_search", "arguments": {"query": "rust"}}</tool_call>"#;
    let (cleaned, calls) = recover_tool_calls_from_content(input);
    assert_eq!(cleaned, "");
    assert_eq!(calls.len(), 1);
    assert_eq!(calls[0].name, "web_search");
}

#[test]
fn recover_no_tool_calls_returns_empty() {
    let input = "Just normal text with no tool calls.";
    let (cleaned, calls) = recover_tool_calls_from_content(input);
    assert_eq!(cleaned, "Just normal text with no tool calls.");
    assert!(calls.is_empty());
}

#[test]
fn recover_malformed_json_skipped() {
    let input = "<function_call>not json</function_call>rest";
    let (cleaned, calls) = recover_tool_calls_from_content(input);
    assert_eq!(cleaned, "rest");
    assert!(calls.is_empty());
}

#[test]
fn recover_multiple_tool_calls() {
    let input = r#"<tool_call>{"name": "a", "arguments": {}}</tool_call>text<tool_call>{"name": "b", "arguments": {}}</tool_call>"#;
    let (cleaned, calls) = recover_tool_calls_from_content(input);
    assert_eq!(cleaned, "text");
    assert_eq!(calls.len(), 2);
    assert_eq!(calls[0].name, "a");
    assert_eq!(calls[1].name, "b");
}

// ── New INTERNAL_TAGS: invoke, tool_calls ─────────────────────────

#[test]
fn clean_response_strips_invoke_tags() {
    let input = "Answer here<invoke name=\"exec\"><arg name=\"cmd\">ls</arg></invoke> done";
    let cleaned = clean_response(input);
    assert_eq!(cleaned, "Answer here done");
}

#[test]
fn clean_response_strips_tool_calls_wrapper() {
    let input = "<tool_calls>some tool call content</tool_calls>The result is 42.";
    let cleaned = clean_response(input);
    assert_eq!(cleaned, "The result is 42.");
}

#[test]
fn clean_response_word_invoke_in_prose_preserved() {
    // The word "invoke" in plain English is NOT inside XML tags — must survive.
    let input = "You can invoke the function by passing arguments.";
    assert_eq!(clean_response(input), input);
}

/// Existing tool_call recovery is NOT broken by new INTERNAL_TAGS.
/// TOOL_CALL_TAGS ("function_call", "tool_call") are separate from INTERNAL_TAGS.
#[test]
fn recover_tool_calls_unaffected_by_new_internal_tags() {
    let input = r#"<tool_call>{"name": "exec", "arguments": {"command": "ls"}}</tool_call>"#;
    let (cleaned, calls) = recover_tool_calls_from_content(input);
    assert_eq!(cleaned, "");
    assert_eq!(calls.len(), 1);
    assert_eq!(calls[0].name, "exec");
}

/// clean_response strips leaked <invoke> but does NOT interfere with
/// proper tool call recovery (which runs separately in the runner).
#[test]
fn clean_response_strips_malformed_invoke_leftovers() {
    let input = "Here is the result. <invoke name=\"exec\">leftover</invoke>";
    let cleaned = clean_response(input);
    assert_eq!(cleaned, "Here is the result.");
}

// ── strip_trailing_stop_tokens ──────────────────────────────

#[test]
fn trailing_strips_eom_token() {
    let input = "Hello world!<|eom|>";
    assert_eq!(strip_trailing_stop_tokens(input), "Hello world!");
}

#[test]
fn trailing_preserves_mid_text_token() {
    // A model explaining tokenizers — mid-text token must survive.
    let input = "The stop token is <|eom|> for this model.";
    assert_eq!(strip_trailing_stop_tokens(input), input);
}

#[test]
fn trailing_strips_unknown_future_token() {
    let input = "Answer<|some_future_stop|>";
    assert_eq!(strip_trailing_stop_tokens(input), "Answer");
}

#[test]
fn trailing_strips_with_trailing_whitespace() {
    let input = "Hello<|eom|>  \n";
    assert_eq!(strip_trailing_stop_tokens(input), "Hello");
}

#[test]
fn trailing_strips_stacked_tokens() {
    let input = "Hello<|eom|><|end|>";
    assert_eq!(strip_trailing_stop_tokens(input), "Hello");
}

#[test]
fn trailing_preserves_non_token_pipe() {
    let input = "Keep <|not a token|>";
    assert_eq!(strip_trailing_stop_tokens(input), input);
}

#[test]
fn trailing_preserves_empty_pipe() {
    let input = "Keep <||>";
    assert_eq!(strip_trailing_stop_tokens(input), input);
}

#[test]
fn trailing_no_match() {
    let input = "normal text";
    assert_eq!(strip_trailing_stop_tokens(input), input);
}

// ── clean_response with eom ───────────────────────────────────

#[test]
fn clean_response_strips_eom_from_jamba() {
    let input = "Why don't scientists trust atoms?\nBecause they make up everything!<|eom|>";
    assert_eq!(
        clean_response(input),
        "Why don't scientists trust atoms?\nBecause they make up everything!"
    );
}

#[test]
fn recovery_preserves_interstitial_text_and_stops_on_overflow() {
    let block = r#"<function_call>{"name":"exec","arguments":{}}</function_call>"#;
    let (text, calls) = recover_tool_calls_from_content(&format!("one{block}two{block}three"));
    assert_eq!(text, "onetwothree");
    assert_eq!(calls.len(), 2);
    let (_, calls) = recover_tool_calls_from_content(&block.repeat(4096));
    assert_eq!(calls.len(), crate::streaming::MAX_TOOL_CALLS + 1);
}
