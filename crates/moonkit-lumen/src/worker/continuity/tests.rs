use super::*;

#[tokio::test]
async fn only_plain_followups_overlap_the_directory_sync() -> anyhow::Result<()> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("session.json");
    let mut previous: State = serde_json::from_value(serde_json::json!({
        "cwd": "/work", "version": 1, "history": []
    }))?;
    let answer = vec![ChatMessage::user("hello"), ChatMessage::assistant("hi")];
    let start = |state: &mut State| Continuation {
        pending: Mutex::new(Some(Pending {
            images: HistoryImages::Included,
            path: path.clone(),
            durability: Default::default(),
            state: state.header(),
        })),
        ..Default::default()
    };
    for (warm, interrupted) in [(false, false), (true, false), (true, true)] {
        previous.history = (if warm {
            answer.clone()
        } else {
            vec![]
        })
        .into();
        previous.interrupted = interrupted;
        let turn = start(&mut previous);
        let deferred = turn
            .save(answer.clone(), Step::Answer(&mut previous))
            .await
            .map_err(|_| anyhow::anyhow!(STORAGE))?;
        assert_eq!(deferred, warm && !interrupted);
        let saved: State = serde_json::from_slice(&std::fs::read(&path)?)?;
        assert_eq!(*saved.history, answer);
        if deferred {
            super::super::journal::sync_parent(&path)?;
        }
    }
    previous.interrupted = false;
    let tools = start(&mut previous);
    for step in [Step::Tools, Step::Answer(&mut previous)] {
        let deferred = tools
            .save(answer.clone(), step)
            .await
            .map_err(|_| anyhow::anyhow!(STORAGE))?;
        assert!(!deferred);
    }
    Ok(())
}

#[test]
fn recovery_preserves_the_verified_role_and_literal_user_markup() {
    let body = "<role>Reviewer</role>\n<memory>\nprevious prompt\n</memory>\nInstructions\n";
    let user = "new words <memory>\nliteral\n</memory>";
    let mut message = ChatMessage::user(format!(
        "<sheprd device=\"phone_app\" sum=\"{:016x}\">\n{body}</sheprd>\n{user}",
        crate::context::checksum(body)
    ));
    omit_start_memory(&mut message);
    let ChatMessage::User {
        content: UserContent::Text(text),
        ..
    } = &message
    else {
        panic!("lost user message");
    };
    assert!(
        text.contains("phone_app") && text.contains("Reviewer") && text.contains("Instructions")
    );
    assert!(!text.contains("previous prompt"));
    strip_notes(std::slice::from_mut(&mut message));
    assert_eq!(message, ChatMessage::user(user));
}

#[test]
fn only_verified_sheprd_prefixes_are_removed_from_portable_history() {
    let note = "private chat settings\n";
    let tagged = format!(
        "<sheprd sum=\"{:016x}\">\n{note}</sheprd>\n",
        crate::context::checksum(note)
    );
    let literal = "<sheprd sum=\"wrong\">\nuser example\n</sheprd>";
    let mut messages = [
        ChatMessage::user(format!("{tagged}{tagged}question")),
        ChatMessage::user_multimodal(vec![ContentPart::Text(format!("{tagged}next"))]),
        ChatMessage::user(literal),
    ];
    strip_notes(&mut messages);
    assert_eq!(messages[0], ChatMessage::user("question"));
    assert_eq!(
        messages[1],
        ChatMessage::user_multimodal(vec![ContentPart::Text("next".into())])
    );
    assert_eq!(messages[2], ChatMessage::user(literal));
}

#[tokio::test]
async fn failed_directory_sync_keeps_the_new_tool_checkpoint_and_stops_the_worker()
-> anyhow::Result<()> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("session.json");
    let state: State =
        serde_json::from_value(serde_json::json!({"cwd":"/work","version":1,"history":[]}))?;
    let durability = Arc::new(super::super::effects::Durability::failing());
    let turn = Continuation {
        pending: Mutex::new(Some(Pending {
            images: HistoryImages::Included,
            path: path.clone(),
            state,
            durability: durability.clone(),
        })),
        ..Default::default()
    };
    assert!(
        turn.checkpoint(&[ChatMessage::user("after tool")])
            .await
            .is_err()
    );
    assert!(durability.failed());
    let disk: State = serde_json::from_slice(&std::fs::read(path)?)?;
    assert!(disk.interrupted);
    let guard = turn
        .pending
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    assert_eq!(
        disk.checkpoint,
        guard.as_ref().and_then(|p| p.state.checkpoint.clone())
    );
    Ok(())
}

#[tokio::test]
async fn text_only_requests_keep_earlier_images_in_every_saved_checkpoint() -> anyhow::Result<()> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("session.json");
    let note = "private settings\n";
    let original = Arc::new(vec![ChatMessage::user_multimodal(vec![
        ContentPart::Text(format!(
            "<sheprd sum=\"{:016x}\">\n{note}</sheprd>\nbefore",
            crate::context::checksum(note)
        )),
        ContentPart::Image {
            media_type: "image/png".into(),
            data: "eA==".into(),
        },
        ContentPart::Text("after".into()),
    ])]);
    let (mut request, images) = HistoryImages::omit(&original);
    strip_notes(&mut request);
    assert_eq!(
        request[0],
        ChatMessage::user_multimodal(vec![
            ContentPart::Text("before".into()),
            ContentPart::Text(OMITTED.into()),
            ContentPart::Text("after".into()),
        ])
    );
    let mut expected = original.as_ref().clone();
    strip_notes(&mut expected);
    let mut previous: State =
        serde_json::from_value(serde_json::json!({"cwd":"/work","version":1,"history":[]}))?;
    let turn = Continuation {
        pending: Mutex::new(Some(Pending {
            path: path.clone(),
            state: previous.header(),
            durability: Default::default(),
            images,
        })),
        ..Default::default()
    };
    request.push(ChatMessage::user("new question"));
    for step in [Step::Tools, Step::Answer(&mut previous)] {
        request.push(ChatMessage::assistant("response"));
        turn.save(request.clone(), step)
            .await
            .map_err(|_| anyhow::anyhow!(STORAGE))?;
        let saved: State = serde_json::from_slice(&std::fs::read(&path)?)?;
        assert_eq!(saved.history[0], expected[0]);
        assert_eq!(saved.history[1..], request[1..]);
        assert_ne!(request[0], expected[0]);
    }
    Ok(())
}
