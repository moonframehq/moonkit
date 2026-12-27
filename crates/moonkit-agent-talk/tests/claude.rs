//! Reads made-up logs of the form Claude Code writes.

use {
    moonkit_agent_talk::{
        Access, App, Approval, Kind, Message, Party, Reader, Shared, Talk, Transcript, Words,
    },
    serde_json::{Value, json},
};

/// A log of `session`, a line for each value, a second apart from `start`.
fn log(session: &str, start: u32, lines: &[Value]) -> Vec<String> {
    let lines = lines.iter().enumerate().map(|(at, line)| {
        let mut line = line.clone();
        let second = start + at as u32;
        let time = format!("2026-12-26T10:{:02}:{:02}.000Z", second / 60, second % 60);
        line["timestamp"] = json!(time);
        line["uuid"] = json!(format!("{session}-{at}"));
        line["sessionId"] = json!(session);
        line.to_string()
    });
    lines.collect()
}

fn read(talk: &mut Talk, lines: &[String]) {
    let mut reader = Reader::new(App::Claude);
    for line in lines {
        talk.extend(reader.line(line.as_bytes()));
    }
    assert_eq!(reader.unread(), 0);
}

fn transcript(lines: &[Value]) -> Transcript {
    let mut talk = Talk::default();
    read(&mut talk, &log("s1", 0, lines));
    talk.transcript()
}

fn typed(text: &str) -> Value {
    json!({ "type": "user", "cwd": "/repo", "message": { "role": "user", "content": text } })
}

fn says(text: &str, stop: &str) -> Value {
    json!({ "type": "assistant", "message": {
        "stop_reason": stop, "content": [{ "type": "text", "text": text }] } })
}

fn calls(id: &str, name: &str, input: Value) -> Value {
    json!({ "type": "assistant", "message": { "stop_reason": "tool_use", "content": [
        { "type": "tool_use", "id": id, "name": name, "input": input }] } })
}

fn answers(id: &str, text: &str, result: Value) -> Value {
    json!({ "type": "user", "toolUseResult": result, "message": { "content": [
        { "type": "tool_result", "tool_use_id": id, "content": text }] } })
}

fn fails(id: &str, text: &str) -> Value {
    json!({ "type": "user", "toolUseResult": text, "message": { "content": [
        { "type": "tool_result", "tool_use_id": id, "is_error": true, "content": text }] } })
}

fn kinds(transcript: &Transcript) -> Vec<Kind> {
    let messages = transcript.messages.iter();
    messages.map(|message| message.kind).collect()
}

fn words(message: &Message) -> &str {
    match &message.words {
        Words::Said(excerpt) => &excerpt.text,
        Words::Sealed | Words::Silent => "",
    }
}

fn agent(id: &str) -> Party {
    Party::Agent(moonkit_agent_talk::AgentId(id.to_owned()))
}

#[test]
fn a_turn_is_a_prompt_and_its_last_words() {
    let talk = transcript(&[
        typed("Why is search slow?"),
        says("Let me look.", "tool_use"),
        says("It has no index.", "end_turn"),
    ]);
    assert_eq!(kinds(&talk), [Kind::Prompt, Kind::Reply]);
    assert_eq!(talk.messages[0].from, Party::User);
    assert_eq!(talk.messages[0].to, agent("s1"));
    assert_eq!(words(&talk.messages[1]), "It has no index.");
}

#[test]
fn notes_an_app_puts_before_the_words_are_left_out() {
    let sent = "<sheprd device=\"phone\">\n<chat>\nx\n</chat>\n</sheprd>Fix it";
    let talk = transcript(&[
        typed(sent),
        typed("<system-reminder>only a note</system-reminder>"),
        typed("<div> does not close, why?"),
    ]);
    assert_eq!(kinds(&talk), [Kind::Prompt, Kind::Prompt]);
    assert_eq!(words(&talk.messages[0]), "Fix it");
    assert_eq!(words(&talk.messages[1]), "<div> does not close, why?");
}

#[test]
fn a_sub_agent_is_known_by_what_it_was_started_for() {
    let talk = transcript(&[
        typed("Find it"),
        calls(
            "t1",
            "Agent",
            json!({ "description": "Find the index", "prompt": "Where?" }),
        ),
        answers(
            "t1",
            "In index.rs",
            json!({
            "agentId": "a1", "status": "completed",
            "content": [{ "type": "text", "text": "In index.rs" }] }),
        ),
    ]);
    assert_eq!(kinds(&talk), [Kind::Prompt, Kind::Task, Kind::Answer]);
    assert_eq!(talk.messages[1].to, agent("s1/agent-a1"));
    assert_eq!(talk.messages[2].from, agent("s1/agent-a1"));
    let helper = &talk.agents[1];
    assert_eq!(helper.name.as_deref(), Some("Find the index"));
    assert_eq!(
        helper.parent,
        Some(moonkit_agent_talk::AgentId("s1".to_owned()))
    );
}

#[test]
fn a_sub_agent_in_the_background_answers_later_and_other_tasks_only_wake() {
    let note = |id: &str, call: &str, result: &str| {
        typed(&format!(
            "<task-notification>\n<task-id>{id}</task-id>\n<tool-use-id>{call}</tool-use-id>\n\
             <status>completed</status>\n<summary>Done: {id}</summary>\n{result}</task-notification>"
        ))
    };
    let talk = transcript(&[
        calls(
            "t1",
            "Agent",
            json!({ "description": "Look", "prompt": "Look" }),
        ),
        answers(
            "t1",
            "Started",
            json!({
            "isAsync": true, "status": "async_launched", "agentId": "a1" }),
        ),
        note("b7", "t9", ""),
        note("a1", "t1", "<result>Found it</result>\n"),
    ]);
    assert_eq!(kinds(&talk), [Kind::Task, Kind::Woken, Kind::Answer]);
    assert_eq!(talk.messages[1].from, talk.messages[1].to);
    assert_eq!(talk.messages[2].from, agent("s1/agent-a1"));
    assert_eq!(words(&talk.messages[2]), "Found it");
}

#[test]
fn questions_plans_and_refusals_are_between_the_agent_and_the_person() {
    let talk = transcript(&[
        calls(
            "q",
            "AskUserQuestion",
            json!({ "questions": [{ "question": "Which one?" }] }),
        ),
        answers(
            "q",
            "…",
            json!({ "answers": { "Which one?": "The first" } }),
        ),
        calls("p", "ExitPlanMode", json!({ "plan": "1. Do it" })),
        answers("p", "ok", json!({})),
        calls("e", "Edit", json!({})),
        fails("e", "The user doesn't want to proceed with this tool use."),
        typed("[Request interrupted by user for tool use]"),
    ]);
    assert_eq!(kinds(&talk), [
        Kind::Question,
        Kind::Answer,
        Kind::Plan(Approval::Asked),
        Kind::Plan(Approval::Given),
        Kind::Permission(Approval::Refused),
        Kind::Stop,
    ]);
    assert_eq!(words(&talk.messages[1]), "The first");
    assert_eq!(words(&talk.messages[4]), "Edit");
}

#[test]
fn a_failed_sub_agent_is_a_failure() {
    let talk = transcript(&[
        calls("t1", "Agent", json!({ "prompt": "Look" })),
        fails("t1", "Out of tokens"),
    ]);
    assert_eq!(kinds(&talk), [Kind::Task, Kind::Failure]);
    assert_eq!(talk.messages[0].to, Party::Call("t1".to_owned()));
}

#[test]
fn a_started_chat_is_found_by_its_folder_and_its_brief_told_once() {
    let command = "sheprd worktree create fix/x --base main --agent claude --yes --json --prompt x";
    let made = "{\"worktrees\":[{\"path\":\"/trees/x\",\"branch\":\"fix/x\"}]}";
    let mut talk = Talk::default();
    read(
        &mut talk,
        &log("s1", 0, &[
            calls("c", "Bash", json!({ "command": command })),
            answers("c", made, json!({})),
            json!({ "type": "x" }),
            typed("Worker \"Fix X\" (pane w1) finished. Its last reply:\n\n> All done"),
        ]),
    );
    // Its first line with a time does not say the folder.
    let mut child = typed("Fix X\nwith care");
    child["cwd"] = json!("/trees/x");
    read(
        &mut talk,
        &log("s2", 2, &[json!({ "type": "queue-operation" }), child]),
    );

    let talk = talk.transcript();
    assert_eq!(kinds(&talk), [Kind::Start, Kind::Report]);
    assert_eq!(talk.messages[0].to, agent("s2"));
    assert_eq!(words(&talk.messages[0]), "Fix X\nwith care");
    assert_eq!(talk.messages[1].from, agent("s2"));
    assert_eq!(words(&talk.messages[1]), "It finished.\nAll done");
}

#[test]
fn a_command_that_is_only_named_did_nothing() {
    let talk = transcript(&[
        calls(
            "a",
            "Bash",
            json!({ "command": "grep -rn 'sheprd chat new' docs" }),
        ),
        answers("a", "docs/cli.md: sheprd chat new", json!({})),
        calls(
            "b",
            "Bash",
            json!({ "command": "echo \"sheprd lock claim x\"" }),
        ),
        answers("b", "", json!({})),
        calls(
            "c",
            "Bash",
            json!({ "command": "herdr pane run --help | head" }),
        ),
        answers("c", "", json!({})),
        calls(
            "d",
            "Bash",
            json!({ "command": "/app/sheprd lock claim a.rs" }),
        ),
        fails("d", "busy"),
    ]);
    assert_eq!(kinds(&talk), []);
}

#[test]
fn what_agents_share_is_a_party_of_its_own() {
    let command = "cd x && /app/sheprd memory add --kind fact \"a; b\"; git status";
    let talk = transcript(&[
        calls("a", "Bash", json!({ "command": command })),
        answers("a", "Remembered", json!({})),
        calls("b", "mcp__boards__board_read", json!({ "board": "plan" })),
        answers("b", "[]", json!({})),
    ]);
    assert_eq!(kinds(&talk), [
        Kind::Shared(Access::Changed),
        Kind::Shared(Access::Read)
    ]);
    assert_eq!(talk.messages[0].to, Party::Shared(Shared::Memory));
    assert_eq!(words(&talk.messages[0]), "--kind fact \"a; b\"");
    assert_eq!(
        talk.messages[1].to,
        Party::Shared(Shared::Board("plan".to_owned()))
    );
}

#[test]
fn two_sessions_that_write_to_each_other_by_name_are_found_and_told_once() {
    let mut talk = Talk::default();
    read(
        &mut talk,
        &log("s1", 0, &[
            calls(
                "m",
                "SendMessage",
                json!({ "to": "wiki", "message": "Merge first" }),
            ),
            answers("m", "Sent", json!({ "success": true })),
        ]),
    );
    let mut got = typed("<cross-session-message>Merge first</cross-session-message>");
    got["isMeta"] = json!(true);
    got["origin"] = json!({ "kind": "peer", "name": "lead", "body": "Merge first" });
    read(&mut talk, &log("s2", 1, &[got]));

    let talk = talk.transcript();
    assert_eq!(kinds(&talk), [Kind::Message]);
    assert_eq!(talk.messages[0].from, agent("s1"));
    assert_eq!(talk.messages[0].to, agent("s2"));
}

#[test]
fn a_session_run_as_a_program_has_a_parent() {
    let mut talk = Talk::default();
    let came = json!({ "type": "derived-from", "sessionId": "s2",
        "sessions": [{ "id": "s1", "via": "subprocess" }, { "id": "s2", "via": "compact" }] });
    let mut lines = vec![came.to_string()];
    lines.extend(log("s2", 0, &[typed("Suggest four things")]));
    read(&mut talk, &lines);

    let talk = talk.transcript();
    assert_eq!(kinds(&talk), [Kind::Start]);
    assert_eq!(talk.messages[0].from, agent("s1"));
    assert_eq!(words(&talk.messages[0]), "Suggest four things");
}

#[test]
fn a_prompt_given_while_it_works_counts_once() {
    let queued = json!({ "type": "attachment", "attachment": { "type": "queued_command",
        "prompt": "And the tests", "source_uuid": "q1" } });
    let talk = transcript(&[queued.clone(), queued]);
    assert_eq!(kinds(&talk), [Kind::Prompt]);
}

#[test]
fn a_line_that_is_not_understood_is_counted_and_passed_over() {
    let mut reader = Reader::new(App::Claude);
    assert!(reader.line(b"{\"type\":\"user\",").is_empty());
    assert!(reader.line(b"\n").is_empty());
    assert!(
        reader
            .line(br#"{"type":"new-thing","sessionId":"s1"}"#)
            .is_empty()
    );
    assert_eq!(reader.unread(), 1);
}
