use super::*;

#[test]
fn handles_fragmented_unicode_and_preserves_markdown() {
    let (tx, mut rx) = tokio::sync::mpsc::channel(32);
    let mut output = Output::new(&tx, &["lookup"], &[]);
    let text =
        format!("{START}{{\"tool\":\"lookup\",\"arguments\":{{\"key\":\"🌱\"}}}}{END} code: `x`");
    for c in text.chars() {
        output.push(&c.to_string()).unwrap();
    }
    output.finish().unwrap();
    assert!(matches!(
        rx.try_recv(),
        Ok(StreamEvent::ToolCallStart { index: 0, .. })
    ));
    assert!(
        matches!(rx.try_recv(),Ok(StreamEvent::ToolCallArgumentsDelta{index:0,delta}) if delta.contains('🌱'))
    );
    assert!(matches!(
        rx.try_recv(),
        Ok(StreamEvent::ToolCallComplete { index: 0 })
    ));
    let mut text = String::new();
    while let Ok(StreamEvent::Delta(part)) = rx.try_recv() {
        text.push_str(&part);
    }
    assert_eq!(text, " code: `x`");
}

#[test]
fn invalid_or_partial_calls_never_emit_a_tool() {
    for body in [
        r#"{"tool":"other","arguments":{}}"#,
        r#"{"tool":"lookup","arguments":null}"#,
        "{",
    ] {
        let (tx, mut rx) = tokio::sync::mpsc::channel(8);
        let mut output = Output::new(&tx, &["lookup"], &[]);
        assert!(output.push(&format!("{START}{body}{END}")).is_err());
        assert!(rx.try_recv().is_err());
    }
    let (tx, mut rx) = tokio::sync::mpsc::channel(8);
    let mut output = Output::new(&tx, &["lookup"], &[]);
    output.push(START).unwrap();
    assert!(matches!(output.finish(), Err(Error::UnexpectedEof)));
    assert!(rx.try_recv().is_err());
}

#[test]
fn restarted_service_skips_ids_in_resumed_and_compacted_history() {
    let next = AtomicU64::new(1);
    let messages = [
        ChatMessage::assistant_with_tools(None, vec![moonkit_llm::ToolCall {
            id: "local-1".into(),
            name: "lookup".into(),
            arguments: serde_json::json!({}),
            argument_diagnostic: None,
            metadata: None,
        }]),
        ChatMessage::tool("local-2", "a result retained after compaction"),
    ];
    assert_eq!(next_call_id(&messages, &next), "local-3");
    assert_eq!(next_call_id(&messages, &next), "local-4");
}
