//! Kill a real process at every step, then open what it left. This shows what
//! survives the process. What survives a power cut needs a virtual machine.
use {
    super::{process, support::*},
    crate::{
        SqliteStore,
        disk::{Moment, Step},
        marker::State,
    },
    moonkit_lumen::durable::{
        Content, HoldReason, OpenError, Replay, SessionStatus, Store, StoreReader, StoreWriter,
    },
    std::{
        env, fs,
        path::{Path, PathBuf},
    },
};

const ROOT: &str = "MOONKIT_DURABLE_TEST_ROOT";
const STOP: &str = "MOONKIT_DURABLE_TEST_STOP";
const BOOT: &str = "MOONKIT_DURABLE_TEST_BOOT";

/// The child's whole life, from opening or creating a session to closing it.
/// It stops at the chosen event, tells the parent which, and waits to be
/// killed. Beside the session it notes what it was told had succeeded.
#[test]
fn child_process() {
    let (Ok(root), Ok(stop), Ok(now)) = (env::var(ROOT), env::var(STOP), env::var(BOOT)) else {
        return;
    };
    let stop: usize = stop.parse().unwrap();
    let mut next = 0;
    let disk = with_hook(Box::new(move |step, moment| {
        if next == stop {
            process::wait_for_the_kill(&event(step, moment));
        }
        next += 1;
        Ok(())
    }));
    let root = PathBuf::from(root);
    let store = SqliteStore::new(root.join("sessions"), Some(now.parse().unwrap()));
    let note = |name: &str, text: &str| fs::write(root.join(name), text).unwrap();

    let mut writer = match store.view(&scope("one"), NOW) {
        Ok(_) => store.open_on(&scope("one"), NOW, disk).unwrap(),
        Err(_) => store.create_on(&scope("one"), disk).unwrap(),
    };
    if is_held(&writer) {
        writer.close().unwrap();
        return;
    }
    keep(&mut writer, ATTACHED).unwrap();
    note("kept", "");
    let reset = generation(&writer).reset();
    for (transition, done) in [
        (create_chat(), "created"),
        (admit(reset, "run"), "admitted"),
        (begin("run", 0), "asked"),
        (respond("run", 1, &["a"]), "answered"),
        (intend("run", "a", "e1", Replay::Never), "dispatched"),
        (record("run", "e1"), "settled"),
        (advance("run", 0), "advanced"),
    ] {
        let committed = commit(&mut writer, transition).unwrap();
        note("acknowledged", &committed.sequence.to_string());
        note(done, "");
    }
    writer.close().unwrap();
}

/// Run the child, kill it at event `stop` and return that event. `None` if it
/// finished first.
fn kill_at(sandbox: &Sandbox, now: char, stop: usize) -> Option<String> {
    process::run("tests::crash::child_process", &[
        (ROOT, sandbox.root.path().to_str().unwrap()),
        (STOP, &stop.to_string()),
        (BOOT, &boot(now).to_string()),
    ])
}

fn event(step: Step, moment: Moment) -> String {
    format!("{step:?} {moment:?}")
}

/// Kill at each event in turn. Returns the events, each with the notes that
/// were there.
fn each_kill(
    prepare: impl Fn() -> Sandbox,
    now: char,
    check: impl Fn(&Sandbox, &str),
) -> Vec<(String, Vec<String>)> {
    let mut events = Vec::new();
    loop {
        let sandbox = prepare();
        let Some(reached) = kill_at(&sandbox, now, events.len()) else {
            assert_eq!(sandbox.state(), Some(State::Clean));
            return events;
        };
        check(&sandbox, &reached);
        let notes = fs::read_dir(sandbox.root.path()).unwrap();
        let notes = notes.map(|note| note.unwrap().file_name().into_string().unwrap());
        events.push((reached, notes.collect()));
    }
}

fn noted(root: &Path, name: &str) -> bool {
    root.join(name).exists()
}

/// As `store.create` leaves it, and closed.
fn created() -> Sandbox {
    let sandbox = Sandbox::new();
    let writer = sandbox.store.create(&scope("one")).unwrap();
    writer.close().unwrap();
    sandbox
}

#[test]
fn a_killed_worker_loses_nothing_and_is_not_held() {
    for prepare in [Sandbox::new, created] {
        let events = each_kill(prepare, 'a', |sandbox, reached| {
            let root = sandbox.root.path();
            let writer = match sandbox.try_open('a') {
                Ok(writer) => writer,
                Err(OpenError::Unknown) => {
                    assert!(!noted(root, "kept"), "{reached}");
                    return;
                },
                Err(error) => panic!("{reached}: {error:?}"),
            };
            assert!(!is_held(&writer), "{reached}");

            // Opening added one commit. One more may have been written without
            // its acknowledgement.
            let found = session(&writer).session.commits - 1;
            if let Ok(sequence) = fs::read_to_string(root.join("acknowledged")) {
                let sequence: u64 = sequence.parse().unwrap();
                assert!(
                    [sequence, sequence + 1].contains(&found),
                    "{reached}: {found} after {sequence}"
                );
            }
            let open = open_effects(&writer);
            if noted(root, "settled") {
                assert_eq!(open, [""; 0], "{reached}");
            } else if noted(root, "dispatched") && reached == event(Step::Commit, Moment::Before) {
                assert_eq!(open, ["e1"], "{reached}");
            }
            // Attachments stay exactly as long as a submission names them.
            let stored = read(&writer, Content::of(ATTACHED));
            if noted(root, "admitted") {
                assert_eq!(stored.unwrap().unwrap(), ATTACHED, "{reached}");
            } else if !noted(root, "created") {
                assert!(stored.is_none(), "{reached}");
            }
        });

        // Between the intent's commit and its sync, which is also the one
        // place where the action is recorded but was not dispatched.
        assert!(events.iter().any(|(reached, notes)| {
            *reached == event(Step::LogSync, Moment::Before)
                && notes.contains(&"answered".into())
                && !notes.contains(&"dispatched".into())
        }));
        // Between the attachment's rename and the exit.
        assert!(events.iter().any(|(reached, notes)| {
            *reached == event(Step::ContentRename, Moment::After) && !notes.contains(&"kept".into())
        }));
        for step in [
            Step::ContentSync,
            Step::Checkpoint,
            Step::MarkerWrite,
            Step::MarkerRename,
            Step::MarkerDirectory,
        ] {
            for moment in [Moment::Before, Moment::After] {
                assert!(
                    events
                        .iter()
                        .any(|(reached, _)| *reached == event(step, moment)),
                    "{step:?} {moment:?}"
                );
            }
        }
    }
}

#[test]
fn a_kill_between_the_intent_and_its_sync_keeps_the_barrier() {
    let found = std::cell::Cell::new(false);
    each_kill(created, 'a', |sandbox, reached| {
        let root = sandbox.root.path();
        let intended = *reached == event(Step::LogSync, Moment::Before)
            && noted(root, "answered")
            && !noted(root, "dispatched");
        if intended {
            found.set(true);
            let mut writer = sandbox.open('a');
            assert_eq!(open_effects(&writer), ["e1"]);
            let again = intend("run", "a", "e2", Replay::Never);
            commit(&mut writer, again).unwrap_err();
        }
    });
    assert!(found.get());
}

/// As if the machine restarted after the kill, whatever had reached the disk.
#[test]
fn a_restart_after_a_kill_holds_unless_the_exit_was_complete() {
    each_kill(created, 'a', |sandbox, reached| {
        let before = sandbox.state();
        let held = is_held(&sandbox.open('b'));
        assert_eq!(held, before == Some(State::Open), "{reached}");
    });
}

#[test]
fn a_restart_after_a_killed_creation_never_looks_new_once_it_had_records() {
    each_kill(Sandbox::new, 'a', |sandbox, reached| {
        match sandbox.try_open('b') {
            Ok(writer) => {
                let clean = reached == event(Step::MarkerRename, Moment::After)
                    || reached.starts_with("MarkerDirectory");
                let closed = noted(sandbox.root.path(), "advanced") && clean;
                assert_eq!(is_held(&writer), !closed, "{reached}");
            },
            Err(OpenError::Unknown) => assert!(!noted(sandbox.root.path(), "kept"), "{reached}"),
            Err(error) => panic!("{reached}: {error:?}"),
        }
    });
}

#[test]
fn a_kill_while_recording_a_loss_finds_it_again() {
    let events = each_kill(Sandbox::crashed, 'b', |sandbox, reached| {
        let status = session(&sandbox.open('b')).session.status;
        let SessionStatus::Held { reason, .. } = status else {
            panic!("{reached}: not held");
        };
        assert_eq!(reason, HoldReason::MayHaveLostCommits);
        // What the reset left uncertain is still there to review.
        assert_eq!(open_effects(&sandbox.open('b')), ["e1"]);
    });
    // The case the plan names: recorded, but the old marker still in place.
    let at = |wanted: String| {
        let found = events.iter().position(|(reached, _)| *reached == wanted);
        found.unwrap()
    };
    assert!(
        at(event(Step::LogSync, Moment::After)) < at(event(Step::MarkerRename, Moment::Before))
    );
}

#[test]
fn a_killed_writer_releases_its_lock() {
    let sandbox = created();
    // Any event after the lock was taken.
    assert!(kill_at(&sandbox, 'a', 4).is_some());
    sandbox.open('a').conversations().unwrap();
}
