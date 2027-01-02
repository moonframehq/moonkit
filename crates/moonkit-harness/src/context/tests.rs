use {
    super::{bound, budget, compact_tool_results_oldest_first_in_place, estimate_prompt_tokens},
    moonkit_llm::{ChatMessage, ContentPart, ToolCall},
    serde_json::{Value, json},
};

fn prompt(text: &str) -> (Vec<ChatMessage>, Vec<Value>) {
    let args = json!({(text):[text, true, false, null, 0, -1.5, 1e80, u64::MAX, {}, []]});
    let call = ToolCall {
        id: text.into(),
        name: text.into(),
        arguments: args.clone(),
        argument_diagnostic: None,
        metadata: None,
    };
    (
        vec![
            ChatMessage::system(text),
            ChatMessage::user_named(text, "user".repeat(32)),
            ChatMessage::assistant(text),
            ChatMessage::assistant_with_tools(None, vec![call.clone()]),
            ChatMessage::assistant_with_tools(Some(text.into()), vec![call.clone(), call]),
            ChatMessage::tool(text, text),
        ],
        vec![json!({}), args],
    )
}

#[test]
fn long_plain_text_fits_without_serializing_the_whole_history() {
    let text = "x".repeat(4096);
    let messages = [ChatMessage::user(&text), ChatMessage::assistant(&text)];
    // Enough for two text messages and their envelopes, far below the
    // worst case if every byte had needed a six-byte JSON escape.
    assert!(bound::fits(&messages, &[], 2 * (4096 + 128) / 4));
    let exact = estimate_prompt_tokens(&messages, &[]);
    assert!(!bound::fits(&messages, &[], exact - 1));
}

#[test]
fn fast_path_never_underestimates_escaped_messages_or_nested_arguments() {
    let controls: String = (0..=31).map(char::from).collect();
    for text in ["", &controls, &"\0".repeat(512), &"\\\"🌙\r\n".repeat(101)] {
        let (messages, tools) = prompt(text);
        assert!(bound::fits(&messages, &tools, 1_000_000));
        for message in &messages {
            let single = std::slice::from_ref(message);
            let exact = estimate_prompt_tokens(single, &[]);
            assert!(!bound::fits(single, &[], exact - 1));
        }
        for tool in &tools {
            let single = std::slice::from_ref(tool);
            let exact = estimate_prompt_tokens(&[], single);
            assert!(!bound::fits(&[], single, exact - 1));
        }
    }
}

#[test]
fn provider_metadata_and_multimodal_content_always_take_the_exact_path() {
    let images = ChatMessage::user_multimodal(vec![ContentPart::Image {
        media_type: "image/png".into(),
        data: "sample".into(),
    }]);
    assert!(!bound::fits(&[images], &[], usize::MAX));
    let (mut history, _) = prompt("tool");
    for message in &mut history {
        if let ChatMessage::Assistant { tool_calls, .. } = message {
            for call in tool_calls {
                call.metadata = Some(Default::default());
            }
        }
    }
    assert!(!bound::fits(&history, &[], usize::MAX));
}

#[test]
fn both_compaction_decisions_match_serialized_cost_even_at_thresholds() {
    let (mut history, tools) = prompt(&"a\n".repeat(120));
    history.push(ChatMessage::tool("second", "x".repeat(4096)));
    let total = estimate_prompt_tokens(&history, &tools);
    for ratio in [0.1_f32, 0.5, 0.75, 0.9, 0.95] {
        for window in [
            1,
            total,
            total * 4 / 3 - 1,
            total * 4 / 3,
            total * 4 / 3 + 1,
            total * 2,
            total * 10,
            200_000,
        ] {
            let mut expected = history.clone();
            let saved = compact_tool_results_oldest_first_in_place(
                &mut expected,
                total.saturating_sub(window * 75 / 100),
            );
            let cap = (window as f64 * f64::from(ratio)).round() as usize;
            let fits = total.saturating_sub(saved) <= cap.min(window * 90 / 100);
            let mut actual = history.clone();
            assert_eq!(budget(&mut actual, &tools, window as u32, ratio), fits);
            assert_eq!(actual, expected);
        }
    }
}
