//! Stores keep these forms on disk. Change one only with a way to read what
//! is there.

use {
    crate::durable::{
        Body, CheckpointHeader, Conversation, Destination, Effect, EntryHeader, KeptHeader,
        Payload, Phase, Run, Session, Submission, SubmissionKind,
    },
    serde::{Serialize, de::DeserializeOwned},
    serde_json::{Value, json},
};

fn reads_and_writes<T: Serialize + DeserializeOwned>(saved: Value) -> T {
    let value = serde_json::from_value::<T>(saved.clone()).unwrap();
    assert_eq!(serde_json::to_value(&value).unwrap(), saved);
    value
}

#[test]
fn a_session_reads_its_saved_form() {
    reads_and_writes::<Session>(json!({
        "generation": {"reset": 2, "writer": 7},
        "status": {"Held": {"reason": "MayHaveLostCommits", "since": 5}},
        "commits": 9,
    }));
}

#[test]
fn a_run_reads_its_saved_form() {
    reads_and_writes::<Run>(json!({
        "id": "run", "conversation": "chat", "submission": "prompt",
        "confirmed_under": 2, "head": 3, "attempts": 1,
        "usage": {
            "input_tokens": 1, "output_tokens": 2,
            "cache_read_tokens": 3, "cache_write_tokens": 4,
        },
        "lost_ms": 8,
        "phase": {"Responded": {
            "usage": {
                "input_tokens": 1, "output_tokens": 2,
                "cache_read_tokens": 3, "cache_write_tokens": 4,
            },
            "tasks": [
                {"id": "t1", "call": "c1", "tool": "edit_file",
                    "state": {"Open": {"effect": "effect"}}},
                {"id": "t2", "call": "c2", "tool": "edit_file", "state": "Pending"},
                {"id": "t3", "call": "c3", "tool": "edit_file", "state": "Ran"},
                {"id": "t4", "call": "c4", "tool": "edit_file", "state": "NotRun"},
            ],
        }},
    }));
}

#[test]
fn a_stopped_run_reads_its_saved_form() {
    let phase = |work: Value| json!({"Cancelling": {"since": 4, "work": work}});
    reads_and_writes::<Phase>(phase(json!("Nothing")));
    reads_and_writes::<Phase>(phase(json!({"Request": {
        "number": 1, "destination": "provider",
        "budget": {"output_tokens": null, "active_ms": 5},
        "began": 3,
        "status": {"InFlight": {"writer": {"reset": 0, "writer": 1}}},
    }})));
    reads_and_writes::<Phase>(phase(json!({"Batch": {
        "usage": {
            "input_tokens": 1, "output_tokens": 2,
            "cache_read_tokens": 3, "cache_write_tokens": 4,
        },
        "tasks": [],
    }})));
}

/// A store keeps the payloads of these beside them.
#[test]
fn headers_read_their_saved_form() {
    reads_and_writes::<EntryHeader>(json!({
        "conversation": "chat", "head": 3, "run": "run", "steering": ["queued"],
    }));
    reads_and_writes::<CheckpointHeader>(json!({"run": "run", "head": 3}));
    for kind in ["Intent", "Success", "Failure"] {
        reads_and_writes::<KeptHeader>(json!({"run": "run", "task": "task", "kind": kind}));
    }
}

#[test]
fn a_conversation_reads_its_saved_form() {
    reads_and_writes::<Conversation>(json!({
        "id": "chat",
        "state": {"Live": {
            "head": 3, "active": "run", "log": {"version": 1, "bytes": "b2s="},
        }},
    }));
}

#[test]
fn an_effect_reads_its_saved_form() {
    reads_and_writes::<Effect>(json!({
        "id": "effect", "conversation": "chat", "run": "run", "task": "task",
        "action": {"tool": "edit_file", "target": "a"},
        "replay": "Never", "evidence": null,
        "status": {"InFlight": {"writer": {"reset": 0, "writer": 1}}},
    }));
}

/// The digest was computed apart from this code, with Python's hashlib over
/// the documented layout.
#[test]
fn a_submission_reads_its_saved_form() {
    let saved = reads_and_writes::<Submission>(json!({
        "id": "prompt", "conversation": "chat", "reset": 0,
        "fingerprint": "v1:4eb0f99bd237d5044a02c46257cb3abe1a82e8b0ed14167489f9b960d162ab48",
        "body": {
            "kind": "Prompt", "destination": "provider",
            "input": {"version": 1, "bytes": "aGk="},
            "attachments": [{
                "name": "a.txt", "media_type": "text/plain",
                "content": {
                    "len": 3,
                    "sha256": "7692c3ad3540bb803c020b3aee66cd8887123234ea0c6e7143c0add73ff431ed",
                },
            }],
        },
    }));
    let Body {
        kind,
        destination,
        input,
        ..
    } = saved.body();
    assert_eq!(*kind, SubmissionKind::Prompt);
    assert_eq!(*destination, Destination("provider".into()));
    assert_eq!(*input, Payload::new(1, "hi"));
}
