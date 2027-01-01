use {super::*, serde_json::json};

fn make_user(text: &str) -> Value {
    json!({
        "role": "user",
        "content": text
    })
}

fn make_assistant(text: &str) -> Value {
    json!({
        "role": "assistant",
        "content": text
    })
}

fn make_assistant_with_tools(text: &str, tool_names: &[&str]) -> Value {
    let calls: Vec<Value> = tool_names
        .iter()
        .map(|name| {
            json!({
                "id": format!("call_{name}"),
                "type": "function",
                "function": {
                    "name": name,
                    "arguments": "{}"
                }
            })
        })
        .collect();
    json!({
        "role": "assistant",
        "content": text,
        "tool_calls": calls
    })
}

fn make_tool_result(tool_name: &str, content: &str, success: bool) -> Value {
    json!({
        "role": "tool_result",
        "tool_name": tool_name,
        "content": content,
        "success": success
    })
}

// ── summarize_messages ──────────────────────────────────────────

#[test]
fn summarize_messages_basic() {
    let messages = vec![
        make_user("hello"),
        make_assistant("hi there"),
        make_user("how are you"),
        make_assistant("doing well"),
    ];
    let summary = summarize_messages(&messages);
    assert!(summary.contains("<summary>"));
    assert!(summary.contains("</summary>"));
    assert!(summary.contains("user=2"));
    assert!(summary.contains("assistant=2"));
    assert!(summary.contains("tool=0"));
    assert!(summary.contains("Scope: 4 earlier messages"));
}

#[test]
fn summarize_messages_with_tools() {
    let messages = vec![
        make_user("run a search"),
        make_assistant_with_tools("searching", &["search", "read_file"]),
        make_tool_result("search", "found 5 files", true),
        make_tool_result("read_file", "file contents", true),
    ];
    let summary = summarize_messages(&messages);
    assert!(summary.contains("Tools mentioned: read_file, search"));
    assert!(summary.contains("tool=2"));
}

#[test]
fn summarize_messages_key_files() {
    let messages = vec![make_user(
        "Update crates/chat/src/compaction.rs and src/main.rs next.",
    )];
    let summary = summarize_messages(&messages);
    assert!(summary.contains("crates/chat/src/compaction.rs"));
    assert!(summary.contains("src/main.rs"));
}

#[test]
fn summarize_messages_pending_work() {
    let messages = vec![
        make_user("do something"),
        make_assistant("Next: update the tests and follow up on remaining items."),
    ];
    let summary = summarize_messages(&messages);
    assert!(summary.contains("Pending work:"));
    assert!(summary.contains("Next: update the tests"));
}

#[test]
fn summarize_messages_empty() {
    let summary = summarize_messages(&[]);
    assert!(summary.contains("user=0"));
    assert!(summary.contains("assistant=0"));
}

// ── merge_compact_summaries ──────────────────────────────────────

#[test]
fn merge_compact_summaries_first_compaction() {
    let new = "<summary>Conversation summary:\n- Scope: 4 messages.\n- Key timeline:\n  - user: hello\n</summary>";
    let result = merge_compact_summaries(None, new);
    assert_eq!(result, new);
}

#[test]
fn merge_compact_summaries_recompaction() {
    let existing = "<summary>Conversation summary:\n- Scope: 2 messages.\n- Key files: src/main.rs.\n- Key timeline:\n  - user: old\n</summary>";
    let new = "<summary>Conversation summary:\n- Scope: 3 messages.\n- Key files: lib.rs.\n- Key timeline:\n  - user: new\n</summary>";

    let merged = merge_compact_summaries(Some(existing), new);
    assert!(merged.contains("Previously compacted context:"));
    assert!(merged.contains("Newly compacted context:"));
    assert!(merged.contains("Key files: src/main.rs"));
    assert!(merged.contains("Key files: lib.rs"));
    // Old timeline should be dropped, new timeline kept
    assert!(merged.contains("- user: new"));
}

// ── extract_existing_compacted_summary ───────────────────────────

#[test]
fn extract_existing_compacted_summary_detected() {
    let history = vec![json!({
        "role": "user",
        "content": "[Conversation Summary]\n\nSome summary text here"
    })];
    let result = extract_existing_compacted_summary(&history);
    assert_eq!(result, Some("Some summary text here".to_string()));
}

#[test]
fn extract_existing_compacted_summary_not_found() {
    let history = vec![make_user("normal message")];
    let result = extract_existing_compacted_summary(&history);
    assert_eq!(result, None);
}

#[test]
fn extract_existing_compacted_summary_empty_history() {
    let result: Option<String> = extract_existing_compacted_summary(&[]);
    assert_eq!(result, None);
}

// ── get_compact_continuation_message ─────────────────────────────

#[test]
fn get_compact_continuation_message_full() {
    let summary = "<summary>Test summary</summary>";
    let msg = get_compact_continuation_message(summary, true);
    assert!(msg.contains("continued from a previous conversation"));
    assert!(msg.contains("Summary:"));
    assert!(msg.contains("Test summary"));
    assert!(msg.contains("Recent messages are preserved verbatim"));
    assert!(msg.contains("Continue the conversation from where it left off"));
}

#[test]
fn get_compact_continuation_message_no_recent() {
    let summary = "<summary>Test</summary>";
    let msg = get_compact_continuation_message(summary, false);
    assert!(!msg.contains("Recent messages are preserved"));
    assert!(msg.contains("Continue the conversation"));
}

// ── format_compact_summary ───────────────────────────────────────

#[test]
fn format_compact_summary_extracts_tag() {
    let raw = "<analysis>scratch</analysis>\n<summary>Kept work</summary>";
    let formatted = format_compact_summary(raw);
    assert_eq!(formatted, "Summary:\nKept work");
}

#[test]
fn format_compact_summary_no_tags() {
    let raw = "Just plain text summary";
    let formatted = format_compact_summary(raw);
    assert_eq!(formatted, "Just plain text summary");
}

// ── collect_key_files ────────────────────────────────────────────

#[test]
fn collect_key_files_various_extensions() {
    let messages = vec![make_user(
        "Update src/main.rs and crates/lib.ts plus config/config.json and docs/README.md",
    )];
    let files = collect_key_files(&messages);
    assert!(files.contains(&"src/main.rs".to_string()));
    assert!(files.contains(&"config/config.json".to_string()));
    assert!(files.contains(&"docs/README.md".to_string()));
}

#[test]
fn collect_key_files_multiple_tool_calls() {
    // Assistant with multiple simultaneous tool calls — all args should be scanned.
    let messages = vec![json!({
        "role": "assistant",
        "content": "reading files",
        "tool_calls": [
            {
                "id": "call_1",
                "type": "function",
                "function": {
                    "name": "read_file",
                    "arguments": "{\"path\": \"src/main.rs\"}"
                }
            },
            {
                "id": "call_2",
                "type": "function",
                "function": {
                    "name": "read_file",
                    "arguments": "{\"path\": \"lib/core.ts\"}"
                }
            }
        ]
    })];
    let files = collect_key_files(&messages);
    assert!(
        files.contains(&"src/main.rs".to_string()),
        "first tool call file should be found"
    );
    assert!(
        files.contains(&"lib/core.ts".to_string()),
        "second tool call file should be found"
    );
}

// ── helper unit tests ────────────────────────────────────────────

#[test]
fn truncate_to_short() {
    assert_eq!(truncate_to("hello", 10), "hello");
}

#[test]
fn truncate_to_long() {
    let long = "x".repeat(200);
    let truncated = truncate_to(&long, 160);
    assert!(truncated.ends_with('…'));
    assert!(
        truncated.len() <= 163,
        "truncated len should be <= 163, got {}",
        truncated.len()
    );
}

#[test]
fn extract_tag_block_found() {
    let text = "before <foo>content</foo> after";
    assert_eq!(extract_tag_block(text, "foo"), Some("content".to_string()));
}

#[test]
fn extract_tag_block_missing() {
    assert_eq!(extract_tag_block("no tags here", "foo"), None);
}

#[test]
fn strip_tag_block_removes() {
    let text = "before <analysis>junk</analysis> after";
    assert_eq!(strip_tag_block(text, "analysis"), "before  after");
}

#[test]
fn strip_tag_block_anchors_after_start() {
    // Malformed input with end marker before start marker.
    let text = "before </analysis> middle <analysis>junk</analysis> after";
    let result = strip_tag_block(text, "analysis");
    assert!(
        result.contains("before </analysis> middle"),
        "content before start marker should be preserved"
    );
    assert!(
        !result.contains("junk"),
        "content inside tag block should be stripped"
    );
    assert!(
        result.contains("after"),
        "content after end marker should be preserved"
    );
}

#[test]
fn collapse_blank_lines_deduplicates() {
    let text = "a\n\n\nb\n\nc";
    assert_eq!(collapse_blank_lines(text), "a\n\nb\n\nc\n");
}

// ── compute_compaction_summary ──────────────────────────────────

#[test]
fn compute_compaction_summary_basic() {
    let history = vec![
        make_user("hello"),
        make_assistant("hi there"),
        make_user("how are you"),
        make_assistant("doing well"),
    ];
    let summary = compute_compaction_summary(&history).expect("basic history compacts");
    assert!(summary.contains("<summary>"));
    assert!(summary.contains("Scope: 4 earlier messages"));
}

#[test]
fn compute_compaction_summary_empty() {
    // Empty history returns None so callers can surface a meaningful error.
    assert!(compute_compaction_summary(&[]).is_none());
}

// ── summarize_messages timeline truncation ──────────────────────

#[test]
fn summarize_messages_timeline_truncated() {
    // 12 messages: first 3 + last 5 shown, 4 omitted
    let mut messages = Vec::new();
    for i in 0..12 {
        messages.push(make_user(&format!("msg {i}")));
    }
    let summary = summarize_messages(&messages);
    assert!(summary.contains("msg 0"));
    assert!(summary.contains("msg 2"));
    assert!(summary.contains("4 messages omitted"));
    assert!(summary.contains("msg 7"));
    assert!(summary.contains("msg 11"));
    assert!(summary.contains("(4 messages omitted)"));
}

// ── extract_existing_compacted_summary preamble format ──────────

#[test]
fn extract_existing_compacted_summary_preamble_format() {
    let content = "This session is being continued from a previous conversation that ran out of context. \
             The summary below covers the earlier portion of the conversation.\n\nSome summary content";
    let history = vec![json!({
        "role": "user",
        "content": content,
    })];
    let result =
        extract_existing_compacted_summary(&history).expect("preamble-only format extracts");
    assert_eq!(result, "Some summary content");
    assert!(!result.contains("continued from a previous"));
}

#[test]
fn extract_existing_compacted_summary_strips_full_wrapping() {
    // Build the actual persisted shape via the same helper production uses,
    // so the test exercises the real round-trip instead of a hand-rolled
    // approximation that could drift from the builder.
    let raw_summary = "<summary>Actual summary here</summary>";
    let continuation = get_compact_continuation_message(raw_summary, false);
    let persisted = format!("[Conversation Summary]\n\n{continuation}");
    let history = vec![json!({ "role": "user", "content": persisted })];

    let result =
        extract_existing_compacted_summary(&history).expect("production wrapping extracts");
    assert!(result.contains("Actual summary here"));
    assert!(!result.contains("continued from a previous"));
    assert!(!result.contains("Continue the conversation from where it left off"));
}

#[test]
fn extract_existing_compacted_summary_recent_messages_preserved() {
    // When recent_messages_preserved=true, the note sits between the
    // summary and the resume directive separated by newlines — the suffix
    // stripping must still peel off both, not just the directive.
    let raw_summary = "<summary>Inner body</summary>";
    let continuation = get_compact_continuation_message(raw_summary, true);
    let persisted = format!("[Conversation Summary]\n\n{continuation}");
    let history = vec![json!({ "role": "user", "content": persisted })];

    let result = extract_existing_compacted_summary(&history).expect("recent-preserved extracts");
    assert!(result.contains("Inner body"));
    assert!(
        !result.contains("Recent messages are preserved verbatim"),
        "recent-messages note must be stripped, got: {result}"
    );
    assert!(!result.contains("Continue the conversation from where it left off"));
}

// ── collect_key_files expanded extensions ───────────────────────

#[test]
fn collect_key_files_python_and_toml() {
    let messages = vec![make_user(
        "Update src/app.py and config/settings.toml plus deploy/deploy.yaml",
    )];
    let files = collect_key_files(&messages);
    assert!(files.contains(&"src/app.py".to_string()));
    assert!(files.contains(&"config/settings.toml".to_string()));
    assert!(files.contains(&"deploy/deploy.yaml".to_string()));
}

// ── compress_summary (budget enforcement) ───────────────────────

#[test]
fn compress_summary_under_budget_returns_unchanged() {
    let input = "# Summary\n\n- Key point one\n- Key point two\nDone.";
    let result = compress_summary(input);
    assert_eq!(result, input);
}

#[test]
fn compress_summary_over_char_limit() {
    let mut lines = vec!["# Summary".to_string()];
    for i in 0..30 {
        lines.push(format!(
            "- This is line {i} with some padding text to make it longer than usual"
        ));
    }
    let input = lines.join("\n");
    assert!(input.len() > 1_200, "input should exceed 1200 chars");

    let result = compress_summary(&input);
    assert!(
        result.len() <= 1_200,
        "result must be <= 1200 chars, got {}",
        result.len()
    );
    assert!(
        result.contains("lines omitted"),
        "should have omission notice"
    );
}

#[test]
fn compress_summary_over_line_count() {
    let mut lines = vec!["# Summary".to_string()];
    for i in 0..40 {
        lines.push(format!("Line {i}"));
    }
    let input = lines.join("\n");

    let result = compress_summary(&input);
    let result_lines: Vec<&str> = result.lines().collect();
    assert!(
        result_lines.len() <= 25,
        "result should be <= 25 lines (24 + notice), got {}",
        result_lines.len()
    );
    assert!(result.contains("lines omitted"));
}

#[test]
fn compress_summary_long_line_truncation() {
    let long_line: String = "x".repeat(200);
    let input = format!("Header\n{long_line}");
    let result = compress_summary(&input);

    let result_lines: Vec<&str> = result.lines().collect();
    assert_eq!(result_lines.len(), 2);
    assert!(
        result_lines[1].len() <= 160,
        "long line should be <= 160 chars, got {}",
        result_lines[1].len()
    );
}

#[test]
fn compress_summary_deduplication() {
    let input = "Alpha\nalpha\nBeta\nBETA\nGamma";
    let result = compress_summary(input);
    let result_lines: Vec<&str> = result.lines().collect();
    assert_eq!(result_lines, vec!["Alpha", "Beta", "Gamma"]);
}

#[test]
fn compress_summary_header_preservation() {
    let mut lines = vec!["# Section One".to_string()];
    for i in 0..30 {
        lines.push(format!(
            "Body line {i} with enough text to fill up space here"
        ));
    }
    lines.push("## Section Two".to_string());
    for i in 0..10 {
        lines.push(format!("- Bullet {i} important"));
    }
    let input = lines.join("\n");

    let result = compress_summary(&input);
    assert!(
        result.contains("# Section One"),
        "headers should be preserved"
    );
    assert!(
        result.contains("## Section Two"),
        "second header should be preserved"
    );
    assert!(result.contains("lines omitted"));
}

#[test]
fn compress_summary_priority_drops_other_before_bullets() {
    // Build input that exceeds line budget with both bullets and plain lines.
    let mut lines = vec![String::new()];
    for i in 0..20 {
        lines.push(format!("Plain body line number {i} with filler text"));
    }
    for i in 0..10 {
        lines.push(format!("- Important bullet point {i}"));
    }
    let input = lines.join("\n");

    let result = compress_summary(&input);

    // Count retained bullets vs plain lines.
    let retained_bullets: Vec<_> = result
        .lines()
        .filter(|l| l.trim_start().starts_with('-'))
        .collect();
    let retained_plain: Vec<_> = result
        .lines()
        .filter(|l| {
            let t = l.trim_start();
            !t.is_empty() && !t.starts_with('#') && !t.starts_with('-') && !t.starts_with("[")
        })
        .collect();

    // All 10 bullets must survive since they have higher priority.
    assert_eq!(
        retained_bullets.len(),
        10,
        "all bullets should be retained when there are fewer bullets than budget space"
    );
    // Some plain lines must be dropped (only 23 slots for 30 non-header lines).
    assert!(
        retained_plain.len() < 20,
        "some plain lines should be dropped to fit budget"
    );
}

#[test]
fn compress_summary_empty_input() {
    assert_eq!(compress_summary(""), "");
    assert_eq!(compress_summary("   "), "");
}

#[test]
fn compress_summary_single_very_long_line() {
    let long_line = "a".repeat(2_000);
    let result = compress_summary(&long_line);

    assert!(
        result.len() <= 160,
        "single long line should be truncated, got {} chars",
        result.len()
    );
}

#[test]
fn compress_summary_protects_summary_tags_under_budget_pressure() {
    // Build a summary that exceeds the 1200-char budget due to timeline entries.
    // Timeline alone can reach 8 entries × ~160 chars ≈ 1280 chars.
    let mut lines = vec!["<summary>".to_string(), "Conversation summary:".to_string()];
    lines.push("- Scope: 50 messages.".to_string());
    lines.push("- Tools mentioned: exec, read_file, write_file.".to_string());
    lines.push("- Key files referenced: src/main.rs, lib/core.ts.".to_string());
    lines.push("- Key timeline:".to_string());
    for i in 0..15 {
        lines.push(format!(
                "  - user: This is a long timeline entry number {i} with enough padding to push the total over budget"
            ));
    }
    lines.push("</summary>".to_string());
    let input = lines.join("\n");
    assert!(input.len() > 1_200, "test input must exceed budget");

    let result = compress_summary(&input);
    assert!(
        result.starts_with("<summary>\n"),
        "opening <summary> must remain at the start, got: {result}"
    );
    assert!(
        result.ends_with("\n</summary>"),
        "closing </summary> must remain at the end, got: {result}"
    );
    assert!(
        result.len() <= 1_200,
        "result must fit within budget, got {} chars",
        result.len()
    );

    // The tag wrapping must still be parseable structurally — i.e. the
    // body text should live *between* the tags, not after the closing tag.
    let inner = extract_tag_block(&result, "summary").expect("summary tags wrap content");
    assert!(
        inner.contains("- Scope: 50 messages"),
        "body content must be inside <summary>...</summary>, got: {inner}"
    );
}
