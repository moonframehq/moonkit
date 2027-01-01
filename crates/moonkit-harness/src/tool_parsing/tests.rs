use super::*;

#[test]
fn parse_single_fenced_block() {
    let text = r#"Let me check that.
```tool_call
{"tool": "exec", "arguments": {"command": "ls -la"}}
```
Done."#;
    let (calls, remaining) = parse_tool_calls_from_text(text);
    assert_eq!(calls.len(), 1);
    assert_eq!(calls[0].name, "exec");
    assert_eq!(calls[0].arguments["command"], "ls -la");
    let rem = remaining.unwrap();
    assert!(rem.contains("Let me check that."));
    assert!(rem.contains("Done."));
}

#[test]
fn parse_multiple_fenced_blocks() {
    let text = r#"Step 1:
```tool_call
{"tool": "exec", "arguments": {"command": "mkdir test"}}
```
Step 2:
```tool_call
{"tool": "exec", "arguments": {"command": "cd test"}}
```"#;
    let (calls, remaining) = parse_tool_calls_from_text(text);
    assert_eq!(calls.len(), 2);
    assert_eq!(calls[0].arguments["command"], "mkdir test");
    assert_eq!(calls[1].arguments["command"], "cd test");
    let rem = remaining.unwrap();
    assert!(rem.contains("Step 1:"));
    assert!(rem.contains("Step 2:"));
}

#[test]
fn parse_xml_function_call() {
    let text = r#"<tool_call>
<function=exec>
<parameter=command>pwd</parameter>
</function>
</tool_call>"#;
    let (calls, remaining) = parse_tool_calls_from_text(text);
    assert_eq!(calls.len(), 1);
    assert_eq!(calls[0].name, "exec");
    assert_eq!(calls[0].arguments["command"], "pwd");
    // All text is inside the block, so remaining should be empty/None.
    assert!(
        remaining.is_none() || remaining.as_deref() == Some(""),
        "remaining: {remaining:?}"
    );
}

#[test]
fn parse_xml_function_preserves_falsy_and_null_values() {
    let text = r#"<tool_call>
<function=grep>
<parameter=offset>0</parameter>
<parameter=multiline>false</parameter>
<parameter=type>null</parameter>
</function>
</tool_call>"#;
    let (calls, remaining) = parse_tool_calls_from_text(text);
    assert_eq!(calls.len(), 1);
    assert_eq!(calls[0].name, "grep");
    assert_eq!(calls[0].arguments["offset"], 0);
    assert_eq!(calls[0].arguments["multiline"], false);
    assert!(calls[0].arguments["type"].is_null());
    assert!(
        remaining.is_none() || remaining.as_deref() == Some(""),
        "remaining: {remaining:?}"
    );
}

#[test]
fn parse_bare_json() {
    let text = r#"I'll run that command now: {"tool": "exec", "arguments": {"command": "whoami"}} and report back."#;
    let (calls, remaining) = parse_tool_calls_from_text(text);
    assert_eq!(calls.len(), 1);
    assert_eq!(calls[0].name, "exec");
    let rem = remaining.unwrap();
    assert!(rem.contains("I'll run that command now:"));
    assert!(rem.contains("and report back."));
}

#[test]
fn parse_bare_json_with_trailing_comma() {
    let text = r#"{"tool": "calc", "arguments": {"expression": "2+2",}}"#;
    let (calls, _) = parse_tool_calls_from_text(text);
    assert_eq!(calls.len(), 1);
    assert_eq!(calls[0].name, "calc");
}

#[test]
fn parse_bare_json_preserves_falsy_and_null_values() {
    let text = r#"{"tool": "grep", "arguments": {"offset": 0, "multiline": false, "type": null}}"#;
    let (calls, _) = parse_tool_calls_from_text(text);
    assert_eq!(calls.len(), 1);
    assert_eq!(calls[0].name, "grep");
    assert_eq!(calls[0].arguments["offset"], 0);
    assert_eq!(calls[0].arguments["multiline"], false);
    assert!(calls[0].arguments["type"].is_null());
}

#[test]
fn backward_compat_parse_tool_call_from_text() {
    let text = r#"```tool_call
{"tool": "exec", "arguments": {"command": "ls"}}
```"#;
    let (tc, remaining) = parse_tool_call_from_text(text).unwrap();
    assert_eq!(tc.name, "exec");
    assert!(
        remaining.is_none() || remaining.as_deref() == Some(""),
        "remaining: {remaining:?}"
    );
}

#[test]
fn looks_like_failed_tool_call_positive() {
    assert!(looks_like_failed_tool_call(&Some(
        r#"Here's what I'll do: {"tool": "exec", "arguments": {BROKEN"#.into()
    )));
    assert!(looks_like_failed_tool_call(&Some(
        "tool_call something".into()
    )));
}

#[test]
fn looks_like_failed_tool_call_negative() {
    assert!(!looks_like_failed_tool_call(&None));
    assert!(!looks_like_failed_tool_call(&Some(
        "Hello, how can I help?".into()
    )));
}

#[test]
fn no_tool_calls_returns_original_text() {
    let text = "Just a normal response with no tool calls.";
    let (calls, remaining) = parse_tool_calls_from_text(text);
    assert!(calls.is_empty());
    assert_eq!(remaining.as_deref(), Some(text));
}

#[test]
fn fenced_with_malformed_json_repaired() {
    let text = r#"```tool_call
{"tool": "exec", "arguments": {"command": "ls",}}
```"#;
    let (calls, _) = parse_tool_calls_from_text(text);
    assert_eq!(calls.len(), 1);
    assert_eq!(calls[0].name, "exec");
}

#[test]
fn synthetic_ids_are_unique() {
    let id1 = new_synthetic_tool_call_id("text");
    let id2 = new_synthetic_tool_call_id("text");
    assert_ne!(id1, id2);
    assert!(id1.len() <= SYNTHETIC_TOOL_CALL_ID_MAX_LEN);
}

// ── invoke XML format ─────────────────────────────────────────────

#[test]
fn parse_single_invoke_block() {
    let text = r#"I'll execute the command.
<invoke name="exec"><arg name="command">ls -la</arg></invoke>
Done."#;
    let (calls, remaining) = parse_tool_calls_from_text(text);
    assert_eq!(calls.len(), 1);
    assert_eq!(calls[0].name, "exec");
    assert_eq!(calls[0].arguments["command"], "ls -la");
    let rem = remaining.unwrap();
    assert!(rem.contains("I'll execute the command."));
    assert!(rem.contains("Done."));
}

#[test]
fn parse_invoke_multiple_args() {
    let text = r#"<invoke name="web_fetch"><arg name="url">https://example.com</arg><arg name="method">GET</arg></invoke>"#;
    let (calls, remaining) = parse_tool_calls_from_text(text);
    assert_eq!(calls.len(), 1);
    assert_eq!(calls[0].name, "web_fetch");
    assert_eq!(calls[0].arguments["url"], "https://example.com");
    assert_eq!(calls[0].arguments["method"], "GET");
    assert!(
        remaining.is_none() || remaining.as_deref() == Some(""),
        "remaining: {remaining:?}"
    );
}

#[test]
fn looks_like_failed_invoke() {
    assert!(looks_like_failed_tool_call(&Some(
        r#"<invoke name="exec"><arg name="command">ls"#.into()
    )));
}

#[test]
fn extract_xml_attr_basic() {
    assert_eq!(
        extract_xml_attr(r#" name="exec" id="1""#, "name"),
        Some("exec")
    );
    assert_eq!(extract_xml_attr(r#" name="exec" id="1""#, "id"), Some("1"));
    assert_eq!(extract_xml_attr(r#" name="exec""#, "missing"), None);
}

// ── Backward compatibility: existing formats unaffected by invoke parser ──

/// Fenced blocks must still work identically after adding the invoke parser.
#[test]
fn backward_compat_fenced_still_works() {
    let text = r#"```tool_call
{"tool": "exec", "arguments": {"command": "pwd"}}
```"#;
    let (calls, remaining) = parse_tool_calls_from_text(text);
    assert_eq!(calls.len(), 1);
    assert_eq!(calls[0].name, "exec");
    assert_eq!(calls[0].arguments["command"], "pwd");
    assert!(
        remaining.is_none() || remaining.as_deref() == Some(""),
        "remaining: {remaining:?}"
    );
}

/// XML <function=...> format must still work identically.
#[test]
fn backward_compat_function_xml_still_works() {
    let text = r#"<function=exec>
<parameter=command>ls</parameter>
</function>"#;
    let (calls, remaining) = parse_tool_calls_from_text(text);
    assert_eq!(calls.len(), 1);
    assert_eq!(calls[0].name, "exec");
    assert_eq!(calls[0].arguments["command"], "ls");
    assert!(
        remaining.is_none() || remaining.as_deref() == Some(""),
        "remaining: {remaining:?}"
    );
}

/// Bare JSON must still work identically.
#[test]
fn backward_compat_bare_json_still_works() {
    let text = r#"Let me run: {"tool": "exec", "arguments": {"command": "whoami"}}"#;
    let (calls, remaining) = parse_tool_calls_from_text(text);
    assert_eq!(calls.len(), 1);
    assert_eq!(calls[0].name, "exec");
    let rem = remaining.unwrap();
    assert!(rem.contains("Let me run:"));
}

// ── Invoke parser edge cases ──────────────────────────────────────

/// Invoke without any <arg> children should NOT produce a tool call.
#[test]
fn invoke_without_args_not_parsed() {
    let text = r#"<invoke name="exec"></invoke>"#;
    let (calls, remaining) = parse_tool_calls_from_text(text);
    assert!(
        calls.is_empty(),
        "invoke with no args should not produce a call"
    );
    assert_eq!(remaining.as_deref(), Some(text));
}

/// Invoke with missing closing tag is gracefully skipped.
#[test]
fn invoke_unclosed_skipped() {
    let text = r#"before <invoke name="exec"><arg name="cmd">ls</arg> after"#;
    let (calls, _remaining) = parse_tool_calls_from_text(text);
    assert!(
        calls.is_empty(),
        "unclosed invoke should not produce a call"
    );
}

/// Invoke without name attribute is skipped.
#[test]
fn invoke_missing_name_attr_skipped() {
    let text = r#"<invoke><arg name="cmd">ls</arg></invoke>"#;
    let (calls, _) = parse_tool_calls_from_text(text);
    assert!(calls.is_empty());
}

/// Invoke with empty name is skipped.
#[test]
fn invoke_empty_name_skipped() {
    let text = r#"<invoke name=""><arg name="cmd">ls</arg></invoke>"#;
    let (calls, _) = parse_tool_calls_from_text(text);
    assert!(calls.is_empty());
}

/// Invoke with JSON value in arg body is parsed as structured value.
#[test]
fn invoke_json_arg_value() {
    let text = r#"<invoke name="exec"><arg name="config">{"verbose": true}</arg></invoke>"#;
    let (calls, _) = parse_tool_calls_from_text(text);
    assert_eq!(calls.len(), 1);
    assert_eq!(calls[0].arguments["config"]["verbose"], true);
}

/// Invoke with multiline arg value.
#[test]
fn invoke_multiline_arg_value() {
    let text = r#"<invoke name="exec"><arg name="command">echo "hello
world"</arg></invoke>"#;
    let (calls, _) = parse_tool_calls_from_text(text);
    assert_eq!(calls.len(), 1);
    assert_eq!(calls[0].arguments["command"], "echo \"hello\nworld\"");
}

// ── Mixed format: invoke does not interfere with other parsers ────

/// Fenced block + invoke block together: both parsed correctly.
#[test]
fn mixed_fenced_and_invoke() {
    let text = r#"Step 1:
```tool_call
{"tool": "exec", "arguments": {"command": "mkdir test"}}
```
Step 2:
<invoke name="exec"><arg name="command">cd test</arg></invoke>"#;
    let (calls, remaining) = parse_tool_calls_from_text(text);
    assert_eq!(calls.len(), 2);
    assert_eq!(calls[0].arguments["command"], "mkdir test");
    assert_eq!(calls[1].name, "exec");
    assert_eq!(calls[1].arguments["command"], "cd test");
    let rem = remaining.unwrap();
    assert!(rem.contains("Step 1:"));
    assert!(rem.contains("Step 2:"));
}

/// Multiple invoke blocks in one text.
#[test]
fn multiple_invoke_blocks() {
    let text = r#"<invoke name="exec"><arg name="command">ls</arg></invoke>
<invoke name="web_search"><arg name="query">rust</arg></invoke>"#;
    let (calls, _) = parse_tool_calls_from_text(text);
    assert_eq!(calls.len(), 2);
    assert_eq!(calls[0].name, "exec");
    assert_eq!(calls[1].name, "web_search");
}

// ── looks_like_failed_tool_call: no false positives ──────────────

/// English prose containing "invoke" must NOT be flagged as a failed tool call.
#[test]
fn looks_like_failed_invoke_no_false_positive_english() {
    // No `<invoke` — just the word "invoke" in prose.
    assert!(!looks_like_failed_tool_call(&Some(
        "I'll invoke the API to get results.".into()
    )));
}

/// Valid invoke block that is successfully parsed should NOT be flagged.
#[test]
fn looks_like_failed_invoke_valid_block_not_flagged() {
    // This is a well-formed invoke that parses successfully — parse_tool_call_from_text
    // returns Some, so looks_like_failed_tool_call returns false.
    let valid = r#"<invoke name="exec"><arg name="command">ls</arg></invoke>"#;
    assert!(!looks_like_failed_tool_call(&Some(valid.into())));
}

// ── Zhipu (Z.AI) XML format ─────────────────────────────────────
//
// Regression coverage for GitHub issue #637: Z.AI `tool_mode="text"` falls
// back to a proprietary XML shape that previously leaked into channel
// streams unparsed because none of the sibling collectors recognized it.

#[test]
fn parse_single_zhipu_block() {
    let text = r#"I'll run the command.
<tool_call>exec<arg_key>command</arg_key><arg_value>grep -A20 'hello' /tmp/test.txt</arg_value><arg_key>timeout</arg_key><arg_value>10</arg_value></tool_call>
Done."#;
    let (calls, remaining) = parse_tool_calls_from_text(text);
    assert_eq!(calls.len(), 1);
    assert_eq!(calls[0].name, "exec");
    assert_eq!(
        calls[0].arguments["command"],
        "grep -A20 'hello' /tmp/test.txt"
    );
    // `parse_param_value` promotes JSON-parseable strings — `10` becomes a
    // number, matching how the `<function=...>` collector treats values.
    assert_eq!(calls[0].arguments["timeout"], 10);
    let rem = remaining.unwrap();
    assert!(rem.contains("I'll run the command."));
    assert!(rem.contains("Done."));
}

#[test]
fn parse_zhipu_block_single_arg() {
    let text = r#"<tool_call>web_search<arg_key>query</arg_key><arg_value>rust lifetimes</arg_value></tool_call>"#;
    let (calls, remaining) = parse_tool_calls_from_text(text);
    assert_eq!(calls.len(), 1);
    assert_eq!(calls[0].name, "web_search");
    assert_eq!(calls[0].arguments["query"], "rust lifetimes");
    assert!(
        remaining.is_none() || remaining.as_deref() == Some(""),
        "remaining: {remaining:?}"
    );
}

#[test]
fn parse_multiple_zhipu_blocks() {
    let text = r#"<tool_call>exec<arg_key>command</arg_key><arg_value>ls</arg_value></tool_call>
between
<tool_call>exec<arg_key>command</arg_key><arg_value>pwd</arg_value></tool_call>"#;
    let (calls, remaining) = parse_tool_calls_from_text(text);
    assert_eq!(calls.len(), 2);
    assert_eq!(calls[0].arguments["command"], "ls");
    assert_eq!(calls[1].arguments["command"], "pwd");
    let rem = remaining.unwrap();
    assert!(rem.contains("between"));
}

/// Unclosed Zhipu block is gracefully skipped — no panic, no partial call.
#[test]
fn zhipu_unclosed_block_skipped() {
    let text =
        r#"before <tool_call>exec<arg_key>command</arg_key><arg_value>ls</arg_value> no-close"#;
    let (calls, _remaining) = parse_tool_calls_from_text(text);
    assert!(calls.is_empty());
}

/// Empty tool name is rejected (not a Zhipu block, advance past opener).
#[test]
fn zhipu_empty_tool_name_skipped() {
    let text = r#"<tool_call><arg_key>command</arg_key><arg_value>ls</arg_value></tool_call>"#;
    let (calls, _) = parse_tool_calls_from_text(text);
    assert!(calls.is_empty());
}

/// Tool name with whitespace/punctuation (not a bare identifier) is rejected.
#[test]
fn zhipu_prose_tool_name_skipped() {
    let text = r#"<tool_call>maybe I should</tool_call>"#;
    let (calls, _) = parse_tool_calls_from_text(text);
    assert!(calls.is_empty());
}

/// A valid-looking Zhipu tool name without any arg pairs is ambiguous and
/// should be skipped rather than inventing a zero-argument call.
#[test]
fn zhipu_no_arg_pairs_skipped() {
    let text = r#"<tool_call>exec</tool_call>"#;
    let (calls, remaining) = parse_tool_calls_from_text(text);
    assert!(calls.is_empty());
    assert_eq!(remaining.as_deref(), Some(text));
}

/// A Zhipu block with a JSON body (`<tool_call>{"tool":...}</tool_call>`)
/// must defer to the JSON/recover path — the bare-JSON collector handles
/// it, and the merge step de-overlaps so we don't double-count.
#[test]
fn zhipu_parser_defers_to_json_wrapper() {
    let text = r#"<tool_call>{"tool": "exec", "arguments": {"command": "ls"}}</tool_call>"#;
    let (calls, _) = parse_tool_calls_from_text(text);
    assert_eq!(calls.len(), 1);
    assert_eq!(calls[0].name, "exec");
    assert_eq!(calls[0].arguments["command"], "ls");
}

/// Zhipu arg values that look like JSON should be promoted to structured
/// values (matches sibling collector behavior via `parse_param_value`).
#[test]
fn zhipu_json_arg_value_promoted() {
    let text = r#"<tool_call>exec<arg_key>config</arg_key><arg_value>{"verbose": true}</arg_value></tool_call>"#;
    let (calls, _) = parse_tool_calls_from_text(text);
    assert_eq!(calls.len(), 1);
    assert_eq!(calls[0].arguments["config"]["verbose"], true);
}

/// Zhipu block with a multiline arg value.
#[test]
fn zhipu_multiline_arg_value() {
    let text = "<tool_call>exec<arg_key>command</arg_key><arg_value>echo \"hello\nworld\"</arg_value></tool_call>";
    let (calls, _) = parse_tool_calls_from_text(text);
    assert_eq!(calls.len(), 1);
    assert_eq!(calls[0].arguments["command"], "echo \"hello\nworld\"");
}

/// Empty arg keys are ignored; without any valid key/value pairs the block
/// must be skipped entirely.
#[test]
fn zhipu_empty_arg_key_skipped() {
    let text = r#"<tool_call>exec<arg_key>   </arg_key><arg_value>ls</arg_value></tool_call>"#;
    let (calls, remaining) = parse_tool_calls_from_text(text);
    assert!(calls.is_empty());
    assert_eq!(remaining.as_deref(), Some(text));
}

#[test]
fn zhipu_missing_arg_key_close_skipped() {
    let text = r#"<tool_call>exec<arg_key>command<arg_value>ls</arg_value></tool_call>"#;
    let (calls, remaining) = parse_tool_calls_from_text(text);
    assert!(calls.is_empty());
    assert_eq!(remaining.as_deref(), Some(text));
}

#[test]
fn zhipu_missing_arg_value_open_skipped() {
    let text = r#"<tool_call>exec<arg_key>command</arg_key>ls</tool_call>"#;
    let (calls, remaining) = parse_tool_calls_from_text(text);
    assert!(calls.is_empty());
    assert_eq!(remaining.as_deref(), Some(text));
}

#[test]
fn zhipu_missing_arg_value_close_skipped() {
    let text = r#"<tool_call>exec<arg_key>command</arg_key><arg_value>ls</tool_call>"#;
    let (calls, remaining) = parse_tool_calls_from_text(text);
    assert!(calls.is_empty());
    assert_eq!(remaining.as_deref(), Some(text));
}

/// Exact leaked output from issue #637 must round-trip cleanly.
#[test]
fn zhipu_regression_issue_637() {
    let text = r#"<tool_call>exec<arg_key>command</arg_key><arg_value>grep -A20 'hello' /tmp/test.txt</arg_value><arg_key>timeout</arg_key><arg_value>10</arg_value></tool_call>"#;
    let (calls, remaining) = parse_tool_calls_from_text(text);
    assert_eq!(calls.len(), 1, "expected exactly one parsed tool call");
    assert_eq!(calls[0].name, "exec");
    assert_eq!(
        calls[0].arguments["command"],
        "grep -A20 'hello' /tmp/test.txt"
    );
    assert_eq!(calls[0].arguments["timeout"], 10);
    assert!(
        remaining.is_none() || remaining.as_deref() == Some(""),
        "remaining should be empty, got: {remaining:?}"
    );
}

/// A mixed turn with one fenced block and one Zhipu block must yield two
/// distinct calls in source order and preserve interstitial prose.
#[test]
fn mixed_fenced_and_zhipu() {
    let text = r#"Step 1:
```tool_call
{"tool": "exec", "arguments": {"command": "mkdir test"}}
```
Step 2:
<tool_call>exec<arg_key>command</arg_key><arg_value>cd test</arg_value></tool_call>"#;
    let (calls, remaining) = parse_tool_calls_from_text(text);
    assert_eq!(calls.len(), 2);
    assert_eq!(calls[0].arguments["command"], "mkdir test");
    assert_eq!(calls[1].arguments["command"], "cd test");
    let rem = remaining.unwrap();
    assert!(rem.contains("Step 1:"));
    assert!(rem.contains("Step 2:"));
}

/// A truncated Zhipu block (model was cut off mid-stream) should be flagged
/// as a failed tool call so the runner can trigger the malformed-retry path.
/// Uses `<arg_key>`/`<arg_value>` signal — these are genuinely new markers
/// added for Zhipu support, so we verify they flip the heuristic on.
#[test]
fn looks_like_failed_zhipu_truncated() {
    assert!(looks_like_failed_tool_call(&Some(
        r#"<tool_call>exec<arg_key>command</arg_key><arg_value>grep"#.into()
    )));
}

/// A valid Zhipu block that parses successfully must NOT be flagged as failed.
#[test]
fn looks_like_failed_zhipu_valid_block_not_flagged() {
    let valid = r#"<tool_call>exec<arg_key>command</arg_key><arg_value>ls</arg_value></tool_call>"#;
    assert!(!looks_like_failed_tool_call(&Some(valid.into())));
}

#[test]
fn malformed_candidates_are_scanned_once_and_call_overflow_is_bounded() {
    let unfinished = format!("{{{}", r#""tool":1,"#.repeat(16_384));
    let mut candidates = bare_candidates(&unfinished);
    assert_eq!(candidates.next(), Some(0..unfinished.len()));
    assert_eq!(candidates.next(), None);
    let many = r#"{"tool":"double","arguments":{"value":1}}"#.repeat(4096);
    let (calls, _) = parse_tool_calls_from_text(&many);
    assert_eq!(calls.len(), MAX_TOOL_CALLS + 1);
}
