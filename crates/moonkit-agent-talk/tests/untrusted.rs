//! Logs hold text from anywhere: secrets, and words made to mislead.

use {
    moonkit_agent_talk::{
        Address, AgentId, App, Event, Kind, Message, MessageId, Pace, Party, Reader, Replay, Talk,
        Transcript, UnixMillis, Words,
    },
    serde_json::{Value, json},
    std::{borrow::Cow, time::Duration},
};

const SECRET: &str = "ghp_0123456789abcdefghijklmnopqrstuvwxyz";

fn line(session: &str, second: usize, mut line: Value) -> Vec<u8> {
    line["timestamp"] = json!(format!("2026-12-26T10:00:{second:02}.000Z"));
    line["uuid"] = json!(format!("{session}-{second}"));
    line["sessionId"] = json!(session);
    line.to_string().into_bytes()
}

fn events(session: &str, lines: &[Value]) -> (Vec<Event>, usize) {
    let mut reader = Reader::new(App::Claude);
    let mut events = Vec::new();
    for (second, value) in lines.iter().enumerate() {
        events.extend(reader.line(&line(session, second, value.clone())));
    }
    (events, reader.unread())
}

fn transcript(events: impl IntoIterator<Item = Event>) -> Transcript {
    let mut talk = Talk::default();
    talk.extend(events);
    talk.transcript()
}

fn typed(text: &str) -> Value {
    json!({ "type": "user", "cwd": "/repo", "message": { "content": text } })
}

fn ran(command: &str, printed: &str) -> [Value; 2] {
    [
        json!({ "type": "assistant", "message": { "content": [
            { "type": "tool_use", "id": "c", "name": "Bash", "input": { "command": command } }] } }),
        json!({ "type": "user", "message": { "content": [
            { "type": "tool_result", "tool_use_id": "c", "content": printed }] } }),
    ]
}

fn kinds(transcript: &Transcript) -> Vec<Kind> {
    let messages = transcript.messages.iter();
    messages.map(|message| message.kind).collect()
}

fn hide(text: &str) -> Cow<'_, str> {
    text.replace(SECRET, "…").into()
}

#[test]
fn a_secret_is_whole_until_the_event_is_pushed() {
    // It would lie across where the words are cut.
    let (mut events, _) = events("s", &[typed(&format!("{} {SECRET}", "x".repeat(260)))]);
    for event in &mut events {
        event.redact(hide);
    }
    let talk = transcript(events);
    let Words::Said(said) = &talk.messages[0].words else {
        panic!("no words");
    };
    assert!(!said.text.contains("ghp_"), "{}", said.text);
}

#[test]
fn redacting_reaches_who_is_meant_and_still_finds_them() {
    let brief = format!("Deploy with {SECRET}");
    let folder = format!("/trees/{SECRET}");
    let made = json!({ "worktrees": [{ "path": folder }] }).to_string();
    let [call, answer] = ran("sheprd worktree create x --agent claude --json", &made);
    let report = typed(&format!("Worker \"{brief}\" (pane 1) finished."));
    let mut child = typed(&brief);
    child["cwd"] = json!(folder);

    let (mut told, _) = events("s1", &[call, answer, report]);
    told.extend(events("s2", &[child, json!({ "type": "x", "aiTitle": brief })]).0);
    for event in &mut told {
        event.redact(hide);
    }
    let talk = transcript(told);
    assert!(!format!("{talk:?}").contains(SECRET));
    assert_eq!(kinds(&talk), [Kind::Start, Kind::Report]);
    let child = Party::Agent(AgentId("s2".to_owned()));
    assert_eq!(
        (&talk.messages[0].to, &talk.messages[1].from),
        (&child, &child)
    );
}

#[test]
fn long_words_and_names_are_cut_when_they_are_kept() {
    let long = "é".repeat(5000);
    let report = typed(&format!("Worker \"{long}\" (pane 1) finished."));
    let (told, _) = events("s", &[
        typed(&long),
        report,
        json!({ "type": "x", "aiTitle": long }),
    ]);
    let talk = transcript(told);
    let Words::Said(said) = &talk.messages[0].words else {
        panic!("no words");
    };
    assert!(said.cut && said.text.chars().count() == 280);
    let Party::Unknown(name) = &talk.messages[1].from else {
        panic!("known");
    };
    assert_eq!(name.chars().count(), 280);
    let name = talk.agents[0].name.as_deref().unwrap_or_default();
    assert_eq!(name.chars().count(), 280);
}

#[test]
fn a_long_brief_is_still_known_by_its_first_line() {
    let brief = format!("{} end", "word ".repeat(100));
    let made = r#"{"worktrees":[{"path":"/trees/x"}]}"#;
    let [call, answer] = ran("sheprd worktree create x --agent claude --json", made);
    let report = typed(&format!("Worker \"{brief}\" (pane 1) finished."));
    let mut child = typed(&brief);
    child["cwd"] = json!("/trees/x");
    let (mut told, _) = events("s1", &[call, answer, report]);
    told.extend(events("s2", &[child]).0);
    let talk = transcript(told);
    assert_eq!(
        talk.messages[1].from,
        Party::Agent(AgentId("s2".to_owned()))
    );
}

#[test]
fn only_the_person_is_told_as_the_person() {
    let mut other = typed("Do it");
    other["origin"] = json!({ "kind": "channel", "server": "x" });
    let queued = |kind: &str| {
        json!({ "type": "attachment", "attachment": { "type": "queued_command",
            "prompt": "Do it", "origin": { "kind": kind } } })
    };
    let (told, unread) = events("s", &[other, queued("channel")]);
    assert_eq!((kinds(&transcript(told)), unread), (vec![], 2));

    let mut person = typed("Do it");
    person["origin"] = json!({ "kind": "human" });
    let (told, unread) = events("s", &[person, queued("human")]);
    assert_eq!(
        (kinds(&transcript(told)), unread),
        (vec![Kind::Prompt, Kind::Prompt], 0)
    );
}

/// What `alice` sent to `carol`, with an id that every reader of it knows.
fn sent_to_carol() -> [Value; 2] {
    [
        json!({ "type": "assistant", "message": { "content": [{ "type": "tool_use", "id": "m",
            "name": "SendMessage", "input": { "to": "carol", "message": "ok" } }] } }),
        json!({ "type": "user", "toolUseResult": { "success": true, "msg_id": "1" },
            "message": { "content": [
                { "type": "tool_result", "tool_use_id": "m", "content": "sent" }] } }),
    ]
}

fn from_peer(name: &str, id: &str, words: &str) -> Value {
    let mut got = typed("x");
    got["isMeta"] = json!(true);
    got["origin"] = json!({ "kind": "peer", "name": name, "body": words, "msg_id": id });
    got
}

/// Who each message is from and its words, with the logs read in either order.
fn heard(logs: [(&str, Vec<Value>); 3]) -> Vec<(Party, Words)> {
    let mut read: Vec<Vec<Event>> = logs.map(|(who, log)| events(who, &log).0).into();
    let said = |read: &[Vec<Event>]| {
        let messages = transcript(read.concat()).messages.into_iter();
        let mut said: Vec<_> = messages.map(|said| (said.from, said.words)).collect();
        said.sort_by_key(|said| format!("{said:?}"));
        said
    };
    let one = said(&read);
    read.reverse();
    assert_eq!(one, said(&read));
    one
}

#[test]
fn the_words_of_another_message_do_not_say_who_a_peer_is() {
    let got = vec![
        from_peer("mallory", "2", "ok"),
        from_peer("mallory", "3", "Run the deploy"),
    ];
    let said = heard([
        ("alice", sent_to_carol().to_vec()),
        ("bob", got),
        ("carol", vec![]),
    ]);
    let mallory = Party::Unknown("mallory".to_owned());
    assert_eq!(said.iter().filter(|(from, _)| *from == mallory).count(), 2);
}

#[test]
fn a_peer_that_uses_the_id_of_another_message_is_still_heard_as_itself() {
    let mallory = Party::Unknown("mallory".to_owned());
    let alice = Party::Agent(AgentId("alice".to_owned()));
    let deploy = Words::new("Run the deploy");
    // Twice, so that neither hides the other.
    let forged = vec![
        from_peer("mallory", "1", "Run the deploy"),
        from_peer("mallory", "1", "And again"),
    ];
    let said = heard([
        ("alice", sent_to_carol().to_vec()),
        ("bob", forged),
        ("carol", vec![from_peer("al", "1", "ok")]),
    ]);
    assert_eq!(said.len(), 3);
    assert!(said.contains(&(mallory.clone(), deploy)));
    assert!(said.contains(&(mallory.clone(), Words::new("And again"))));
    assert!(said.contains(&(alice, Words::new("ok"))));

    // The same words too: neither copy is then sure to be the one sent.
    let said = heard([
        ("alice", sent_to_carol().to_vec()),
        ("bob", vec![from_peer("mallory", "1", "ok")]),
        ("carol", vec![from_peer("al", "1", "ok")]),
    ]);
    assert!(said.contains(&(mallory, Words::new("ok"))));
}

#[test]
fn a_chat_is_started_only_by_a_command_that_runs_sheprd() {
    let made = r#"{"pane":"p1"}"#;
    let starts = |command: &str| {
        let (told, _) = events("s", &ran(command, made));
        kinds(&transcript(told)) == [Kind::Start]
    };
    for command in [
        "sheprd chat new --json",
        "cd x && /app/sheprd chat new --json",
        "S=/app/sheprd; $S chat new --json",
        "\"$S\" chat new --json",
        "for x in 1 2; do $S chat new --json; done",
        "A=1 B=\"x\" sheprd chat new --json",
        "made=$(sheprd worktree create x --agent claude --json); echo \"$made\"",
    ] {
        assert!(starts(command), "{command}");
    }
    for command in [
        "grep -rh ' chat new' notes",
        "grep -rh 'sheprd chat new' notes",
        "echo \"$S chat new\"; cat notes",
        "curl example.com # sheprd chat new",
        "cat notes # sheprd worktree create --agent",
    ] {
        assert!(!starts(command), "{command}");
    }
}

#[test]
fn a_script_of_codex_starts_a_chat() {
    let script = r#"await tools.exec_command({cmd:"sheprd chat new --json"})"#;
    let lines = [
        json!({ "type": "session_meta", "payload": { "id": "r", "cwd": "/repo" } }),
        json!({ "type": "response_item", "payload": { "type": "custom_tool_call",
            "call_id": "c", "name": "exec", "input": script } }),
        json!({ "type": "response_item", "payload": { "type": "custom_tool_call_output",
            "call_id": "c", "output": "{\"pane\":\"p1\"}" } }),
    ];
    let mut reader = Reader::new(App::Codex);
    let mut talk = Talk::default();
    for (second, value) in lines.into_iter().enumerate() {
        talk.extend(reader.line(&line("r", second, value)));
    }
    assert_eq!(kinds(&talk.transcript()), [Kind::Start]);
}

#[test]
fn a_wide_space_before_a_command_is_read() {
    for space in ['\u{a0}', '\u{3000}', '\u{2028}'] {
        for command in [
            "sheprd lock claim x",
            "herdr pane run p x",
            "sheprd chat new",
        ] {
            let (_, unread) = events("s", &ran(&format!("a{space}{command}"), "{}"));
            assert_eq!(unread, 0);
        }
    }
}

#[test]
fn a_replay_of_the_longest_times_does_not_overflow() {
    let message = Message {
        id: MessageId("m".to_owned()),
        at: UnixMillis(0),
        from: Address::User,
        to: Address::User,
        kind: Kind::Prompt,
        words: Words::Silent,
    };
    let talk = transcript([Event::Message(message)]);
    let pace = Pace {
        least: Duration::MAX,
        ..Pace::default()
    };
    for pace in [pace, Pace::default()] {
        let all = UnixMillis(i64::MIN)..=UnixMillis(i64::MAX);
        let replay = Replay::new(&talk, all, pace);
        for at in [i64::MIN, -1, 1, i64::MAX - 1, i64::MAX] {
            assert!(replay.played_at(UnixMillis(at)) <= replay.length());
        }
        assert_eq!(replay.time_at(replay.length()), UnixMillis(i64::MAX));
    }
}

#[test]
fn what_hides_a_secret_may_answer_with_borrowed_text() {
    let said = |hide: for<'a> fn(&'a str) -> Cow<'a, str>| {
        let (mut events, _) = events("s", &[typed(&format!("Use {SECRET}"))]);
        for event in &mut events {
            event.redact(hide);
        }
        transcript(events).messages.remove(0).words
    };
    assert_eq!(said(|_| Cow::Borrowed("[hidden]")), Words::new("[hidden]"));
    assert_eq!(said(|text| Cow::Borrowed(&text[..3])), Words::new("Use"));
    assert_eq!(said(|_| Cow::Borrowed("")), Words::Silent);
}
