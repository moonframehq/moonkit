//! What no store can be brought to through commits alone.

use {
    crate::durable::{
        Addition, Attempt, AttemptOutcome, AttemptStatus, Budget, Changes, Commit, Continuity,
        Conversation, ConversationState, Decision, Destination, Ending, Failure, Fingerprint, Head,
        Payload, Phase, PhaseKind, Receipt, ReceiptState, Rejection, ResetGeneration, Responded,
        Response, Resume, Run, RunId, Session, Task, TaskId, TaskState, Told, Transition,
        UnixMillis, View, Wait, WaitOn, WakeCause, decide,
    },
    moonkit_llm::{CompletionResponse, Usage},
    serde_json::json,
};

fn run() -> RunId {
    "run".parse().unwrap()
}

/// A run at head 3 of a conversation now at `head`.
fn view(phase: Phase, head: Head) -> View {
    View {
        session: Session::created(),
        conversation: Some(Conversation {
            id: "chat".parse().unwrap(),
            state: ConversationState::Live {
                head,
                active: Some(run()),
                log: None,
            },
        }),
        receipt: Some(Receipt {
            conversation: "chat".parse().unwrap(),
            submission: "prompt".parse().unwrap(),
            fingerprint: Fingerprint::V1([0; 32]),
            run: run(),
            state: ReceiptState::Active,
        }),
        run: Some(Run {
            id: run(),
            conversation: "chat".parse().unwrap(),
            submission: "prompt".parse().unwrap(),
            confirmed_under: Session::created().generation.reset(),
            head: Head(3),
            attempts: 1,
            usage: Default::default(),
            lost_ms: 0,
            phase,
        }),
        effects: Vec::new(),
        evidence: None,
        missing: Vec::new(),
    }
}

fn commit(view: &View, transition: Transition) -> Commit {
    Commit {
        writer: view.session.generation,
        at: UnixMillis(1),
        transition,
    }
}

/// Something else moved the conversation while the run was parked or between
/// steps. Naming the new head does not help: the run never saw it.
#[test]
fn a_head_moved_behind_the_run_stops_it() {
    let signal = WaitOn::Signal("ci".parse().unwrap());
    let wait = Wait {
        on: signal.clone(),
        expires_at: None,
    };
    let parked = Phase::Parked {
        wait,
        resume: Resume::Ready,
    };
    for (phase, head) in [(parked, Head(3)), (Phase::Ready, Head(4))] {
        let wake = Transition::Wake {
            run: run(),
            head,
            cause: WakeCause::Arrived(signal.clone()),
            state: Payload::new(1, ""),
        };
        let begin = Transition::BeginAttempt {
            run: run(),
            head,
            destination: Destination("scripted".into()),
            budget: Budget::default(),
        };
        let parked = phase.kind() == PhaseKind::Parked;
        let transition = if parked {
            wake
        } else {
            begin
        };
        let moved = view(phase, Head(4));
        let result = decide(moved.clone(), commit(&moved, transition));
        assert_eq!(
            result,
            Err(Rejection::HeadChanged {
                expected: Head(3),
                actual: Head(4),
            })
        );
    }
}

/// Its calls cannot follow history the run never saw, but it must not keep
/// the conversation forever either.
#[test]
fn a_run_whose_head_moved_can_still_be_ended() {
    let response = json!({"usage": Usage::default(), "tasks": [
        {"id": "t", "call": "c", "tool": "edit_file", "state": "Pending"},
    ]});
    let response = serde_json::from_value::<Response>(response).unwrap();
    let finish = |added| Transition::Finish {
        run: run(),
        ending: Ending::Failed {
            failure: Failure::Internal,
            added,
        },
    };
    let added = Addition {
        head: Head(4),
        entries: vec![Payload::new(1, "")],
        log: Payload::new(1, ""),
        steering: Vec::new(),
    };
    let moved = view(Phase::Responded(response.clone()), Head(4));
    let refused = decide(moved.clone(), commit(&moved, finish(Some(added))));
    assert!(matches!(refused, Err(Rejection::HeadChanged { .. })));
    let ended = decide(moved.clone(), commit(&moved, finish(None))).unwrap();
    assert_eq!(ended.changes.unwrap().entries, []);

    let same = view(Phase::Responded(response), Head(3));
    let refused = decide(same.clone(), commit(&same, finish(None)));
    assert!(matches!(refused, Err(Rejection::HistoryMissing { .. })));
}

/// A timeout would read as a failure the model may simply retry.
#[test]
fn an_uncertain_call_is_not_told_as_reported() {
    let task = |state| Task {
        id: "t".parse().unwrap(),
        call: "c".into(),
        tool: "edit_file".into(),
        state,
    };
    let open = task(TaskState::Open {
        effect: "effect".parse().unwrap(),
    });
    assert_eq!(open.told(&[]), Told::Unknown);
    assert!(open.told(&[]).notice().is_some());
    assert_eq!(task(TaskState::Pending).told(&[]), Told::NotRun);
    assert!(Told::NotRun.notice() != Told::Unknown.notice());
}

#[test]
fn records_that_disagree_are_refused() {
    let stop = Transition::Stop { run: run() };
    let good = view(Phase::Ready, Head(3));
    assert!(decide(good.clone(), commit(&good, stop.clone())).is_ok());
    let without_receipt = View {
        receipt: None,
        ..good.clone()
    };
    let mut other_run = good.clone();
    other_run.conversation.as_mut().unwrap().state = ConversationState::Live {
        head: Head(3),
        active: None,
        log: None,
    };
    for broken in [without_receipt, other_run] {
        let commit = commit(&broken, stop.clone());
        assert_eq!(decide(broken, commit), Err(Rejection::RecordsDisagree));
    }
}

#[test]
fn a_reset_changes_both_halves_of_the_generation() {
    let at = UnixMillis(5);
    let first = Session::created();
    let second = first.reopened(Continuity::Intact, at).unwrap();
    assert_eq!(first.generation.reset(), second.generation.reset());
    assert_ne!(first.generation, second.generation);
    let loss = Continuity::MayHaveLostCommits { marker: None };
    // Rolled back to the first writer, the next has the second one's count.
    let reset = first.reopened(loss, at).unwrap();
    assert_ne!(reset.generation, second.generation);
    assert_ne!(reset.generation.reset(), second.generation.reset());
}

/// With nothing left to count from, a small number could repeat one that a
/// forgotten submission carries.
#[test]
fn a_rebuilt_session_never_repeats_a_reset_generation() {
    let at = UnixMillis(1_798_761_600_000);
    let known = Session::rebuilt(Some(ResetGeneration::new(4)), at).unwrap();
    assert_eq!(known.generation.reset().get(), 5);
    let unknown = Session::rebuilt(None, at).unwrap();
    assert!(unknown.generation.reset().get() > 1_798_761_600_000);
    // Another reset keeps the worse reason in view.
    let loss = Continuity::MayHaveLostCommits { marker: None };
    let again = known.reopened(loss, at).unwrap();
    assert_eq!(again.status, known.status);
}

#[test]
fn a_response_with_calls_needs_the_runners_state() {
    let attempt = Attempt {
        number: 1,
        destination: Destination("scripted".into()),
        budget: Budget::default(),
        began: UnixMillis(0),
        status: AttemptStatus::InFlight {
            writer: Session::created().generation,
        },
    };
    let requesting = view(Phase::Requesting(attempt), Head(3));
    let call = json!({"id": "c", "name": "t", "arguments": {},
        "argument_diagnostic": null, "metadata": null});
    let completion = CompletionResponse {
        tool_calls: vec![serde_json::from_value(call).unwrap()],
        ..Default::default()
    };
    let record = |state| Transition::RecordAttempt {
        run: run(),
        attempt: 1,
        outcome: AttemptOutcome::Responded(Responded {
            response: Response::new(&completion, TaskId::random),
            state,
            added: None,
        }),
    };
    let result = decide(requesting.clone(), commit(&requesting, record(None)));
    assert_eq!(result, Err(Rejection::StateMissing));
    let state = Some(Payload::new(1, "state"));
    let taken = decide(
        requesting.clone(),
        commit(&requesting, record(state.clone())),
    );
    let checkpoint = taken.unwrap().changes.unwrap().checkpoint;
    assert_eq!(checkpoint.map(|c| c.state), state);
}

#[test]
fn recording_a_tool_does_not_rewrite_the_runner_state() {
    let ready = view(Phase::Ready, Head(3));
    let begin = Transition::BeginAttempt {
        run: run(),
        head: Head(3),
        destination: Destination("scripted".into()),
        budget: Budget::default(),
    };
    let Decision { changes, .. } = decide(ready.clone(), commit(&ready, begin)).unwrap();
    let Changes {
        checkpoint,
        submission,
        receipt,
        entries,
        kept,
        ..
    } = *changes.unwrap();
    assert_eq!((checkpoint, submission), (None, None));
    assert_eq!(receipt, None);
    assert!(entries.is_empty() && kept.is_empty());
}

/// A commit without an entry would forget that it was taken in.
#[test]
fn steering_needs_an_entry_that_lists_it() {
    let ready = json!({"usage": Usage::default(), "tasks": []});
    let response = serde_json::from_value::<Response>(ready).unwrap();
    let settled = view(Phase::Responded(response), Head(3));
    let advance = Transition::Advance {
        run: run(),
        head: Head(3),
        state: None,
        added: Some(Addition {
            head: Head(3),
            entries: Vec::new(),
            log: Payload::new(1, ""),
            steering: vec!["steer".parse().unwrap()],
        }),
    };
    let refused = decide(settled.clone(), commit(&settled, advance));
    assert_eq!(refused, Err(Rejection::RecordsDisagree));
}
