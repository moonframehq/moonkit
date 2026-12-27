//! Reads made-up logs of the form Codex writes.

use {
    moonkit_agent_talk::{AgentId, App, Kind, Party, Reader, Talk, Transcript, Words},
    serde_json::{Value, json},
};

fn read(talk: &mut Talk, lines: &[(&str, Value)]) {
    let mut reader = Reader::new(App::Codex);
    for (at, (kind, payload)) in lines.iter().enumerate() {
        let time = format!("2026-12-26T10:00:{at:02}.000Z");
        let line = json!({ "timestamp": time, "type": kind, "payload": payload });
        talk.extend(reader.line(line.to_string().as_bytes()));
    }
    assert_eq!(reader.unread(), 0);
}

fn root() -> (&'static str, Value) {
    (
        "session_meta",
        json!({ "id": "r", "source": "vscode", "cwd": "/repo" }),
    )
}

fn helper() -> (&'static str, Value) {
    (
        "session_meta",
        json!({ "id": "h", "session_id": "r", "source": { "subagent": {
        "thread_spawn": { "parent_thread_id": "r", "agent_path": "/root/docs",
            "agent_nickname": "Russell" } } } }),
    )
}

fn between(id: &str, kind: &str, from: &str, to: &str, words: &str) -> (&'static str, Value) {
    let head = format!("Message Type: {kind}\nTask name: {to}\nSender: {from}\nPayload:\n{words}");
    let mut content = vec![json!({ "type": "input_text", "text": head })];
    if words.is_empty() {
        content.push(json!({ "type": "encrypted_content", "encrypted_content": "x" }));
    }
    (
        "response_item",
        json!({ "type": "agent_message", "id": id, "author": from,
        "recipient": to, "content": content }),
    )
}

fn user(text: &str) -> (&'static str, Value) {
    (
        "response_item",
        json!({ "type": "message", "role": "user",
        "content": [{ "type": "input_text", "text": text }] }),
    )
}

fn kinds(transcript: &Transcript) -> Vec<Kind> {
    let messages = transcript.messages.iter();
    messages.map(|message| message.kind).collect()
}

#[test]
fn agents_are_known_by_their_paths_and_hidden_words_are_sealed() {
    let mut talk = Talk::default();
    read(&mut talk, &[
        root(),
        user("Write the docs"),
        ("x", json!({})),
        between("m2", "FINAL_ANSWER", "/root/docs", "/root", "Written"),
    ]);
    read(&mut talk, &[
        helper(),
        // It goes on with its parent's log.
        user("Write the docs"),
        between("m1", "NEW_TASK", "/root", "/root/docs", ""),
    ]);

    let talk = talk.transcript();
    assert_eq!(kinds(&talk), [Kind::Prompt, Kind::Task, Kind::Answer]);
    let (task, answer) = (&talk.messages[1], &talk.messages[2]);
    assert_eq!(task.from, Party::Agent(AgentId("r".to_owned())));
    assert_eq!(task.to, Party::Agent(AgentId("h".to_owned())));
    assert_eq!(task.words, Words::Sealed);
    assert_eq!(answer.from, task.to);
    assert_eq!(answer.words, Words::new("Written"));
    assert_eq!(talk.agents[0].name.as_deref(), Some("docs"));
}

#[test]
fn a_turn_ends_with_a_reply_or_a_stop() {
    let mut talk = Talk::default();
    read(&mut talk, &[
        root(),
        user("# AGENTS.md instructions for /repo\nBe brief"),
        user("<environment_context>\n</environment_context>"),
        (
            "event_msg",
            json!({ "type": "task_complete", "turn_id": "1",
            "last_agent_message": "Done" }),
        ),
        (
            "event_msg",
            json!({ "type": "turn_aborted", "turn_id": "2" }),
        ),
    ]);
    assert_eq!(kinds(&talk.transcript()), [Kind::Reply, Kind::Stop]);
}

#[test]
fn a_question_is_read_in_both_its_forms() {
    let asks = |id: &str, questions: Value| {
        let arguments = json!({ "questions": questions }).to_string();
        (
            "response_item",
            json!({ "type": "function_call", "call_id": id,
            "name": "request_user_input_async", "arguments": arguments }),
        )
    };
    let mut talk = Talk::default();
    read(&mut talk, &[
        root(),
        asks("1", json!([{ "title": "Ship it?" }])),
        asks("2", json!([{ "question": "Which one?" }])),
    ]);
    let words = talk
        .transcript()
        .messages
        .into_iter()
        .map(|message| message.words);
    let words: Vec<Words> = words.collect();
    assert_eq!(words, [Words::new("Ship it?"), Words::new("Which one?")]);
}

#[test]
fn what_a_sub_agent_was_started_with_is_not_its_own() {
    let asks = |id: &str| {
        let arguments = json!({ "questions": [{ "question": "Which?" }] }).to_string();
        (
            "response_item",
            json!({ "type": "function_call", "call_id": id,
            "name": "request_user_input", "arguments": arguments }),
        )
    };
    let settings = |id: &str| {
        (
            "event_msg",
            json!({ "type": "thread_settings_applied", "thread_id": id }),
        )
    };
    let copied = [
        helper(),
        root(),
        settings("r"),
        between("m1", "FINAL_ANSWER", "/root/other", "/root", "x"),
        asks("1"),
    ];
    let own = [
        settings("h"),
        between("m2", "NEW_TASK", "/root", "/root/docs", ""),
    ];
    for own in own {
        let mut talk = Talk::default();
        let task = own.0 == "response_item";
        read(&mut talk, &[&copied[..], &[own, asks("2")]].concat());
        let kinds = kinds(&talk.transcript());
        let expected = [Kind::Task, Kind::Question];
        assert_eq!(kinds, expected[usize::from(!task)..]);
    }
}

#[test]
fn a_command_that_failed_did_nothing() {
    let json = |code: i32| format!("{{\"chunk_id\":\"1\",\"exit_code\":{code},\"output\":\"x\"}}");
    let outputs = [
        ("Process exited with code 1\nOutput:\nbusy".to_owned(), 0),
        ("Process exited with code 0\nOutput:\nyours".to_owned(), 1),
        (
            "Exit code: 2\nWall time: 1 seconds\nOutput:\n".to_owned(),
            0,
        ),
        // What it printed is not what Codex says of it.
        (
            "Process exited with code 0\nOutput:\nExit code: 1".to_owned(),
            1,
        ),
        (json(1), 0),
        (json(0), 1),
        (
            json!({ "output": "x", "metadata": { "exit_code": 1 } }).to_string(),
            0,
        ),
        ("locked".to_owned(), 1),
    ];
    for (output, acts) in outputs {
        let mut talk = Talk::default();
        let arguments = json!({ "cmd": "sheprd lock claim a.rs" }).to_string();
        read(&mut talk, &[
            root(),
            (
                "response_item",
                json!({ "type": "function_call", "call_id": "c",
                "name": "exec_command", "arguments": arguments }),
            ),
            (
                "response_item",
                json!({ "type": "function_call_output", "call_id": "c", "output": output }),
            ),
        ]);
        assert_eq!(talk.transcript().messages.len(), acts, "{output}");
    }
}
