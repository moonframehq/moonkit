use moonkit_llm::sanitize_tool_result;

#[test]
fn test_sanitize_short_input_unchanged() {
    let input = "hello world";
    assert_eq!(sanitize_tool_result(input, 50_000), "hello world");
}

#[test]
fn test_sanitize_truncates_long_input() {
    let input = "x".repeat(1000);
    let result = sanitize_tool_result(&input, 100);
    assert!(result.starts_with("xxxx"));
    assert!(result.contains("[truncated"));
    assert!(result.contains("1000 bytes total"));
}

#[test]
fn test_sanitize_truncate_respects_char_boundary() {
    let input = "é".repeat(100);
    let result = sanitize_tool_result(&input, 51);
    assert!(result.contains("[truncated"));
    let prefix_end = result.find("\n\n[truncated").unwrap();
    assert!(prefix_end <= 51);
    assert_eq!(prefix_end % 2, 0);
}

#[test]
fn test_sanitize_strips_base64_data_uri() {
    let payload = "A".repeat(300);
    let input = format!("before data:image/png;base64,{payload} after");
    let result = sanitize_tool_result(&input, 50_000);
    assert!(!result.contains(&payload));
    assert!(result.contains("[screenshot captured and displayed in UI]"));
    assert!(result.contains("before"));
    assert!(result.contains("after"));
}

#[test]
fn test_sanitize_preserves_short_base64() {
    let payload = "QUFB";
    let input = format!("data:text/plain;base64,{payload}");
    let result = sanitize_tool_result(&input, 50_000);
    assert!(result.contains(payload));
}

#[test]
fn test_sanitize_strips_long_hex() {
    let hex = "a1b2c3d4".repeat(50);
    let input = format!("prefix {hex} suffix");
    let result = sanitize_tool_result(&input, 50_000);
    assert!(!result.contains(&hex));
    assert!(result.contains("[hex data removed"));
    assert!(result.contains("prefix"));
    assert!(result.contains("suffix"));
}

#[test]
fn test_sanitize_preserves_short_hex() {
    let hex = "deadbeef";
    let input = format!("code: {hex}");
    let result = sanitize_tool_result(&input, 50_000);
    assert!(result.contains(hex));
}

#[test]
fn repeated_plain_data_labels_survive_sanitization() {
    let input = "data: sample ".repeat(1000);
    assert_eq!(sanitize_tool_result(&input, input.len()), input);
}

#[test]
fn repeated_labels_before_a_short_payload_preserve_the_following_image() {
    let prefix = format!("{};base64,x ", "data:".repeat(16_384));
    let input = format!("{prefix}data:image/png;base64,{}", "A".repeat(256));
    assert_eq!(
        sanitize_tool_result(&input, input.len()),
        format!("{prefix}[screenshot captured and displayed in UI]")
    );
}
