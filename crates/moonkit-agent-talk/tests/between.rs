//! Messages between sessions of Claude Code, and what is waited for, in
//! made-up logs of the form it writes.

use {
    moonkit_agent_talk::{
        AgentId, App, Approval, Kind, Message, Party, Reader, Talk, Transcript, UnixMillis, Words,
    },
    serde_json::{Value, json},
};

/// A log of `session`, a line for each value, a second apart from `start`.
fn log(session: &str, start: usize, lines: &[Value]) -> Vec<String> {
    let lines = lines.iter().enumerate().map(|(at, line)| {
        let mut line = line.clone();
        let second = start + at;
        let time = format!("2026-12-26T10:{:02}:{:02}.000Z", second / 60, second % 60);
        line["timestamp"] = json!(time);
        line["uuid"] = json!(format!("{session}-{at}"));
        line["sessionId"] = json!(session);
        line.to_string()
    });
    lines.collect()
}

/// Reads `logs` in this order and in the other, which must not matter.
fn transcript(logs: &[Vec<String>]) -> Transcript {
    let read = |logs: &mut dyn Iterator<Item = &Vec<String>>| {
        let mut talk = Talk::default();
        // Each is read twice, as an app that starts again does.
        for log in logs.flat_map(|log| [log, log]) {
            let mut reader = Reader::new(App::Claude);
            for line in log {
                talk.extend(reader.line(line.as_bytes()));
            }
            assert_eq!(reader.unread(), 0);
        }
        talk.transcript()
    };
    let transcript = read(&mut logs.iter());
    assert_eq!(transcript, read(&mut logs.iter().rev()));
    transcript
}

fn typed(text: &str) -> Value {
    json!({ "type": "user", "cwd": "/repo", "message": { "content": text } })
}

fn replies(text: &str) -> Value {
    json!({ "type": "assistant", "message": {
        "stop_reason": "end_turn", "content": [{ "type": "text", "text": text }] } })
}

fn calls(id: &str, name: &str, input: Value) -> Value {
    json!({ "type": "assistant", "message": { "stop_reason": "tool_use", "content": [
        { "type": "tool_use", "id": id, "name": name, "input": input }] } })
}

fn answers(id: &str, result: Value) -> Value {
    json!({ "type": "user", "toolUseResult": result, "message": { "content": [
        { "type": "tool_result", "tool_use_id": id, "content": "ok" }] } })
}

fn fails(id: &str, text: &str) -> Value {
    json!({ "type": "user", "toolUseResult": text, "message": { "content": [
        { "type": "tool_result", "tool_use_id": id, "is_error": true, "content": text }] } })
}

/// A call that sends `words` to `to`, and its answer.
fn sends(id: &str, to: &str, words: &str) -> [Value; 2] {
    [
        calls(id, "SendMessage", json!({ "to": to, "message": words })),
        answers(id, json!({ "success": true, "msg_id": id })),
    ]
}

fn origin(id: Option<&str>, words: &str) -> Value {
    json!({ "kind": "peer", "name": "lead", "body": words, "msg_id": id })
}

/// What was sent as `id`, got by an agent at rest.
fn got(id: Option<&str>, words: &str) -> Value {
    json!({ "type": "user", "isMeta": true, "origin": origin(id, words),
        "message": { "content": words } })
}

/// The same, got by an agent at work.
fn queued(id: Option<&str>, words: &str) -> Value {
    json!({ "type": "attachment", "attachment": { "type": "queued_command",
        "isMeta": true, "prompt": words, "origin": origin(id, words) } })
}

fn agent(id: &str) -> Party {
    Party::Agent(AgentId(id.to_owned()))
}

fn between(transcript: &Transcript) -> Vec<(&Party, &Party)> {
    let messages = transcript.messages.iter();
    messages
        .map(|message| (&message.from, &message.to))
        .collect()
}

fn kinds(transcript: &Transcript) -> Vec<Kind> {
    let messages = transcript.messages.iter();
    messages.map(|message| message.kind).collect()
}

fn waits(transcript: &Transcript) -> usize {
    transcript.moment(UnixMillis(i64::MAX)).waits.len()
}

#[test]
fn a_message_got_while_at_work_is_told() {
    let talk = transcript(&[
        log("a", 0, &sends("m1", "bee", "Merge first")),
        log("b", 2, &[queued(Some("m1"), "Merge first")]),
    ]);
    assert_eq!(kinds(&talk), [Kind::Message]);
    assert_eq!(between(&talk), [(&agent("a"), &agent("b"))]);
}

#[test]
fn the_same_words_sent_to_two_names_reach_the_right_one() {
    let sent = [sends("m1", "bee", "go"), sends("m2", "cee", "go")].concat();
    // The second is got first.
    let talk = transcript(&[
        log("a", 0, &sent),
        log("c", 4, &[got(Some("m2"), "go")]),
        log("b", 5, &[got(Some("m1"), "go")]),
        log("a2", 60, &sends("m3", "cee", "later")),
    ]);
    let (a, b, c) = (agent("a"), agent("b"), agent("c"));
    assert_eq!(between(&talk), [(&a, &b), (&a, &c), (&agent("a2"), &c)]);
}

#[test]
fn without_an_id_words_two_agents_may_have_sent_are_not_guessed_at() {
    let sends = |to: &str| {
        let sent = json!({ "to": to, "message": "go" });
        [calls("x", "SendMessage", sent), answers("x", json!({}))]
    };
    let talk = transcript(&[
        log("a", 0, &sends("cee")),
        log("b", 1, &sends("dee")),
        log("c", 3, &[got(None, "go")]),
    ]);
    let unknown = |name: &str| Party::Unknown(name.to_owned());
    assert_eq!(between(&talk), [
        (&agent("a"), &unknown("cee")),
        (&agent("b"), &unknown("dee")),
        (&unknown("lead"), &agent("c")),
    ]);
}

#[test]
fn without_an_id_each_of_the_same_words_is_paired_once() {
    let sends = |to: &str| {
        let sent = json!({ "to": to, "message": "go" });
        [calls(to, "SendMessage", sent), answers(to, json!({}))]
    };
    let talk = transcript(&[
        log("a", 0, &[sends("bee"), sends("cee")].concat()),
        log("b", 4, &[got(None, "go")]),
        log("c", 5, &[got(None, "go")]),
    ]);
    let a = agent("a");
    assert_eq!(between(&talk), [(&a, &agent("b")), (&a, &agent("c"))]);
}

#[test]
fn a_name_used_again_is_another_agent_from_then_on() {
    let talk = transcript(&[
        log("a", 0, &sends("m1", "bee", "one")),
        log("b", 2, &[got(Some("m1"), "one")]),
        log("a3", 10, &sends("m2", "bee", "two")),
        log("a4", 600, &sends("m3", "bee", "three")),
        log("c", 602, &[got(Some("m3"), "three")]),
        log("a5", 700, &sends("m4", "bee", "four")),
    ]);
    let to: Vec<&Party> = talk.messages.iter().map(|message| &message.to).collect();
    let (b, c) = (agent("b"), agent("c"));
    assert_eq!(to, [&b, &b, &c, &c]);
}

#[test]
fn a_message_from_a_sub_agent_is_from_it() {
    let mut said = got(None, "Half done");
    said["origin"]["senderTaskId"] = json!("a1");
    let talk = transcript(&[log("s", 0, &[said])]);
    assert_eq!(between(&talk), [(&agent("s/agent-a1"), &agent("s"))]);
}

#[test]
fn what_failed_was_not_done() {
    let send = json!({ "to": "zed", "message": "m" });
    let talk = transcript(&[log("s", 0, &[
        calls("1", "mcp__b__board_change", json!({ "board": "plan" })),
        fails("1", "no such board"),
        calls("2", "SendMessage", send.clone()),
        fails("2", "no such session"),
        calls("3", "SendMessage", send),
        answers("3", json!({ "success": false })),
    ])]);
    assert_eq!(kinds(&talk), []);
}

#[test]
fn a_session_run_as_a_program_is_done_once_it_replies() {
    let came = json!({ "type": "derived-from", "sessionId": "s2",
        "sessions": [{ "id": "s1", "via": "subprocess" }] });
    let mut lines = vec![came.to_string()];
    lines.extend(log("s2", 0, &[typed("do"), replies("done")]));
    let talk = transcript(&[lines]);
    assert_eq!(kinds(&talk), [Kind::Start, Kind::Reply]);
    let before = talk.moment(talk.messages[0].at);
    assert!(before.works(&agent("s2")));
    assert_eq!(waits(&talk), 0);
}

#[test]
fn a_refused_sub_agent_is_not_waited_for_and_others_still_are() {
    let start = |id: &str| calls(id, "Agent", json!({ "prompt": "Look" }));
    let refused = "The user doesn't want to proceed with this tool use.";
    let talk = transcript(&[log("s", 0, &[start("1"), start("2"), fails("1", refused)])]);
    assert_eq!(kinds(&talk), [
        Kind::Task,
        Kind::Task,
        Kind::Permission(Approval::Refused),
        Kind::Stop
    ]);
    let moment = talk.moment(UnixMillis(i64::MAX));
    assert!(!moment.works(&Party::Call("1".to_owned())));
    assert!(moment.works(&Party::Call("2".to_owned())));
}

#[test]
fn a_slash_command_counts_once_the_agent_answers_it() {
    let command = |name: &str, given: &str| {
        typed(&format!(
            "<command-name>{name}</command-name>\n<command-message>x</command-message>\n\
             <command-args>{given}</command-args>"
        ))
    };
    let talk = transcript(&[log("s", 0, &[
        command("/model", "opus"),
        typed("<local-command-stdout>Set</local-command-stdout>"),
        command("/clear", ""),
        command("/review", "the diff"),
        replies("Looks good"),
    ])]);
    assert_eq!(kinds(&talk), [Kind::Prompt, Kind::Reply]);
    let words = |message: &Message| message.words.clone();
    assert_eq!(words(&talk.messages[0]), Words::new("/review the diff"));
    assert_eq!(waits(&talk), 0);
}

#[test]
fn a_line_that_is_not_understood_still_says_whose_log_it_is() {
    let mut bad = typed("");
    bad["message"]["content"] = json!([{ "type": "text", "text": 5 }]);
    let mut talk = Talk::default();
    let mut reader = Reader::new(App::Claude);
    for line in log("s", 0, &[bad, typed("hi")]) {
        talk.extend(reader.line(line.as_bytes()));
    }
    assert_eq!(reader.unread(), 1);
    let agents = talk.transcript().agents;
    assert_eq!(agents[0].folder.as_deref(), Some("/repo"));
}

#[test]
fn each_command_of_a_line_counts() {
    let command = "sheprd lock claim a.rs && sheprd memory add \"x; sheprd lock claim b\"\n\
                   sheprd lock release --all";
    let talk = transcript(&[log("s", 0, &[
        calls("1", "Bash", json!({ "command": command })),
        answers("1", json!({})),
    ])]);
    let words: Vec<Words> = talk.messages.into_iter().map(|said| said.words).collect();
    assert_eq!(words, [
        Words::new("a.rs"),
        Words::new("\"x; sheprd lock claim b\""),
        Words::new("--all")
    ]);
}
