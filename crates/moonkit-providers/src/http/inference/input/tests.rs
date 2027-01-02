use {
    super::Body,
    crate::openai_compat::split_responses_instructions_and_input_for_model as split,
    moonkit_llm::{ChatMessage, ContentPart, ToolCall},
    serde_json::{Value, json},
};

#[test]
fn streaming_matches_reference_for_mixed_history() -> serde_json::Result<()> {
    let escaped = "a😀\n\t\0\\\"".repeat(250);
    let messages = vec![
        ChatMessage::system("rules"),
        ChatMessage::user_named(&escaped, "abc"),
        ChatMessage::assistant(&escaped),
        ChatMessage::system("another"),
        ChatMessage::assistant_with_tools(None, vec![]),
        ChatMessage::user_multimodal(vec![
            ContentPart::Text(escaped.clone()),
            ContentPart::Image {
                media_type: "image/png".into(),
                data: "abc".into(),
            },
        ]),
        ChatMessage::assistant_with_tools(Some("read".into()), vec![ToolCall {
            id: "id".into(),
            name: "read".into(),
            arguments: json!({"path":escaped}),
            metadata: None,
            argument_diagnostic: None,
        }]),
        ChatMessage::tool("id", "result"),
        ChatMessage::user("final"),
    ];
    for model in ["gpt-5.6-sol", "gpt-6.2-sol"] {
        for n in 0..=messages.len() {
            let case = messages[..n].to_vec();
            let (instructions, input) = split(model, case.clone());
            let expected =
                json!({"model":model,"input":input,"instructions":instructions,"stream":true});
            let (system, history) = super::separate_instructions(case);
            let (instructions, prefix) = split(model, system);
            let fields =
                json!({"model":model,"input":prefix,"instructions":instructions,"stream":true});
            let encoded = serde_json::to_vec(&Body {
                fields: &fields,
                tools: None,
                history: &history,
            })?;
            assert_eq!(serde_json::from_slice::<Value>(&encoded)?, expected);
        }
    }
    Ok(())
}

#[test]
fn missing_input_cannot_silently_discard_the_history() {
    let history = [ChatMessage::user("must be sent")];
    for fields in [
        json!({}),
        json!({"input": null}),
        json!({"input": "unexpected"}),
    ] {
        assert!(
            serde_json::to_vec(&Body {
                fields: &fields,
                tools: None,
                history: &history
            })
            .is_err()
        );
    }
}

#[test]
fn shared_tools_match_owned_bytes_even_without_history() -> serde_json::Result<()> {
    let tools = vec![json!({"name":"search","parameters":{"type":"object"}})];
    let mut fields = json!({"input":[],"tools":tools,"stream":true});
    let expected = serde_json::to_vec(&fields)?;
    fields["tools"] = Value::Null;
    let body = Body {
        fields: &fields,
        history: &[],
        tools: Some(&tools),
    };
    assert_eq!(serde_json::to_vec(&body)?, expected);
    Ok(())
}
