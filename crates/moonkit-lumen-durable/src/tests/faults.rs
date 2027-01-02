use {
    super::support::*,
    crate::{
        Error, SqliteStore, SqliteWriter,
        disk::{Moment, Step},
        marker::State,
    },
    moonkit_lumen::durable::{
        CommitError, Content, HoldReason, OpenError, Replay, SessionStatus, Store, StoreReader,
        StoreWriter, Target, Transition,
    },
    std::{
        fs,
        sync::{
            Arc, Mutex,
            atomic::{AtomicBool, Ordering},
        },
    },
};

fn position(trace: &[Step], step: Step) -> usize {
    trace
        .iter()
        .position(|found| *found == step)
        .unwrap_or_else(|| panic!("no {step:?} in {trace:?}"))
}

#[test]
fn the_open_marker_is_synced_before_the_first_commit() {
    let sandbox = Sandbox::new();
    let (disk, trace) = traced();
    let writer = sandbox.store.create_on(&scope("one"), disk).unwrap();
    let created = finished(&trace);
    writer.close().unwrap();
    let (disk, trace) = traced();
    drop(sandbox.store.open_on(&scope("one"), NOW, disk).unwrap());
    for steps in [created, finished(&trace)] {
        assert!(
            position(&steps, Step::MarkerDirectory) < position(&steps, Step::Commit),
            "{steps:?}"
        );
    }
}

/// The name of every directory on the way, before anything is in the session.
#[test]
fn a_new_sessions_directories_are_synced_before_its_marker() {
    let synced = |store: &SqliteStore, session: &str| {
        let (disk, trace) = traced();
        drop(store.create_on(&scope(session), disk).unwrap());
        let steps = finished(&trace);
        let first = position(&steps, Step::MarkerWrite);
        let count = |steps: &[Step]| {
            let synced = steps.iter().filter(|step| **step == Step::ParentDirectory);
            synced.count()
        };
        assert_eq!(count(&steps[first..]), 0, "{steps:?}");
        count(&steps[..first])
    };
    let sandbox = Sandbox::new();
    // The root's name and the session's. Again for the second session, since
    // whoever made the root may have died before syncing it.
    assert_eq!(synced(&sandbox.store, "one"), 2);
    assert_eq!(synced(&sandbox.store, "two"), 2);
    // Two more above the root, and the directory that was there already.
    let store = SqliteStore::new(sandbox.root.path().join("a/b/sessions"), None);
    assert_eq!(synced(&store, "one"), 5);
}

#[test]
fn a_loss_is_on_the_disk_before_the_old_marker_is_replaced() {
    let sandbox = Sandbox::crashed();
    let (disk, trace) = traced();
    drop(sandbox.on('b').open_on(&scope("one"), NOW, disk).unwrap());
    assert_eq!(finished(&trace), [
        Step::Commit,
        Step::LogSync,
        Step::Directory,
        Step::MarkerWrite,
        Step::MarkerRename,
        Step::MarkerDirectory,
    ]);
}

#[test]
fn only_a_new_journal_entry_syncs_and_only_once() {
    let sandbox = Sandbox::new();
    let (disk, trace) = traced();
    let mut writer = sandbox.store.create_on(&scope("one"), disk).unwrap();
    finished(&trace);
    assert_eq!(keep(&mut writer, ATTACHED).unwrap(), Content::of(ATTACHED));
    assert_eq!(finished(&trace), [Step::ContentRename]);

    let reset = generation(&writer).reset();
    let (plain, synced) = (vec![Step::Commit], vec![Step::Commit, Step::LogSync]);
    for (transition, expected) in [
        (create_chat(), &plain),
        (admit(reset, "run"), &plain),
        (begin("run", 0), &plain),
        (respond("run", 1, &["a", "b"]), &plain),
        (intend("run", "a", "e1", Replay::Never), &synced),
        (intend("run", "b", "e2", Replay::Allowed), &plain),
        (record("run", "e1"), &plain),
        (record("run", "e2"), &plain),
        (advance("run", 0), &plain),
    ] {
        commit(&mut writer, transition).unwrap();
        assert_eq!(finished(&trace), *expected);
    }
    // Refused, so there is nothing to write.
    assert!(matches!(
        commit(&mut writer, create_chat()),
        Err(CommitError::Rejected(_))
    ));
    assert_eq!(finished(&trace), []);
}

/// What is in the journal table.
fn journaled(writer: &SqliteWriter) -> Vec<String> {
    writer.journaled()
}

#[test]
fn a_settled_entry_goes_only_after_a_later_sync_covers_it() {
    let sandbox = Sandbox::new();
    let mut writer = sandbox.store.create(&scope("one")).unwrap();
    start_edit(&mut writer);
    commit(&mut writer, record("run", "e1")).unwrap();
    // Nothing has synced the outcome.
    assert_eq!(journaled(&writer), ["e1"]);
    drop(writer);
    let mut writer = sandbox.open('a');
    assert_eq!(journaled(&writer), ["e1"]);
    assert_eq!(open_effects(&writer), [""; 0]);
    // This one's sync covers it, so the next one removes it.
    commit(&mut writer, intend("run", "b", "e2", Replay::Never)).unwrap();
    assert_eq!(journaled(&writer), ["e1", "e2"]);
    commit(&mut writer, record("run", "e2")).unwrap();
    for (transition, journal) in [
        (advance("run", 0), vec!["e1", "e2"]),
        (begin("run", 1), vec!["e1", "e2"]),
        (respond("run", 2, &["c"]), vec!["e1", "e2"]),
        (intend("run", "c", "e3", Replay::Never), vec!["e2", "e3"]),
    ] {
        commit(&mut writer, transition).unwrap();
        assert_eq!(journaled(&writer), journal);
    }
    writer.close().unwrap();
    assert_eq!(journaled(&sandbox.open('a')), ["e3"]);
}

/// Every failure while recording a loss must leave one for the next opening,
/// whichever state the session was in.
#[test]
fn a_failure_at_any_step_of_opening_never_loses_a_hold() {
    type Prepare = fn() -> Sandbox;
    let without_marker: Prepare = || {
        let sandbox = Sandbox::closed();
        fs::remove_file(sandbox.files().marker).unwrap();
        sandbox
    };
    let damaged_marker: Prepare = || {
        let sandbox = Sandbox::closed();
        fs::write(sandbox.files().marker, "not a marker").unwrap();
        sandbox
    };
    let lost_after_crash: Prepare = || {
        let sandbox = Sandbox::crashed();
        fs::remove_file(sandbox.files().database).unwrap();
        sandbox
    };
    let lost_after_exit: Prepare = || {
        let sandbox = Sandbox::closed();
        fs::remove_file(sandbox.files().database).unwrap();
        sandbox
    };
    for (number, (prepare, now, reason)) in [
        (
            Sandbox::crashed as Prepare,
            'b',
            HoldReason::MayHaveLostCommits,
        ),
        (without_marker, 'a', HoldReason::MayHaveLostCommits),
        (damaged_marker, 'a', HoldReason::MayHaveLostCommits),
        (lost_after_crash, 'a', HoldReason::DatabaseLost),
        (lost_after_exit, 'a', HoldReason::DatabaseLost),
    ]
    .into_iter()
    .enumerate()
    {
        let (disk, trace) = traced();
        let sandbox = prepare();
        drop(sandbox.on(now).open_on(&scope("one"), NOW, disk).unwrap());
        let events = trace.lock().unwrap().len();
        assert!(events >= 12);
        for index in 0..events {
            let sandbox = prepare();
            let failed = sandbox
                .on(now)
                .open_on(&scope("one"), NOW, failing_at(index));
            assert!(failed.is_err(), "scenario {number}, event {index}");
            // And it stays held once the marker matches this boot.
            for _ in 0..2 {
                let status = session(&sandbox.open(now)).session.status;
                let SessionStatus::Held { reason: found, .. } = status else {
                    panic!("scenario {number}, event {index}: not held");
                };
                // Once the new records exist, a second look may only add that
                // commits are missing, never take the first reason away.
                assert_eq!(found, reason, "scenario {number}, event {index}");
            }
        }
    }
}

#[test]
fn a_failure_at_any_step_of_creating_leaves_a_session_or_none() {
    let (disk, trace) = traced();
    let sandbox = Sandbox::new();
    drop(sandbox.store.create_on(&scope("one"), disk).unwrap());
    let events = trace.lock().unwrap().len();
    for index in 0..events {
        let sandbox = Sandbox::new();
        let failed = sandbox.store.create_on(&scope("one"), failing_at(index));
        assert!(failed.is_err(), "event {index}");
        let writer = match sandbox.try_open('a') {
            Ok(writer) => writer,
            Err(OpenError::Unknown) => sandbox.store.create(&scope("one")).unwrap(),
            Err(error) => panic!("event {index}: {error:?}"),
        };
        assert!(!is_held(&writer), "event {index}");
    }
}

/// Opens normally, then fails `step` while switched on.
fn armed_to_fail(sandbox: &Sandbox, step: Step, at: Moment) -> (SqliteWriter, Arc<AtomicBool>) {
    let on = Arc::new(AtomicBool::new(false));
    let armed = on.clone();
    let disk = with_hook(Box::new(move |now, moment| {
        if armed.load(Ordering::Relaxed) && now == step && moment == at {
            return Err(injected());
        }
        Ok(())
    }));
    let writer = sandbox.store.open_on(&scope("one"), NOW, disk).unwrap();
    (writer, on)
}

#[test]
fn a_failed_sync_blocks_dispatch_and_keeps_the_barrier() {
    for (step, at, recorded) in [
        (Step::LogSync, Moment::Before, true),
        (Step::LogSync, Moment::After, true),
        (Step::Commit, Moment::Before, false),
        (Step::Commit, Moment::After, true),
    ] {
        let sandbox = Sandbox::new();
        let mut writer = sandbox.store.create(&scope("one")).unwrap();
        start_edit(&mut writer);
        commit(&mut writer, record("run", "e1")).unwrap();
        drop(writer);
        let (mut writer, fail) = armed_to_fail(&sandbox, step, at);
        fail.store(true, Ordering::Relaxed);
        let intent = intend("run", "b", "e2", Replay::Never);
        assert!(matches!(
            commit(&mut writer, intent),
            Err(CommitError::Storage(_))
        ));
        // A later sync could succeed without writing what this one lost.
        fail.store(false, Ordering::Relaxed);
        assert!(matches!(
            commit(&mut writer, stop("run")),
            Err(CommitError::Storage(Error::WriterFailed))
        ));
        assert!(matches!(writer.close(), Err(Error::WriterFailed)));
        assert_eq!(sandbox.state(), Some(State::Open));
        let open = open_effects(&sandbox.open('a'));
        assert_eq!(open.len(), usize::from(recorded), "{step:?} {at:?}");
    }
}

#[test]
fn a_refusal_or_a_failed_attachment_leaves_the_writer_usable() {
    let sandbox = Sandbox::crashed();
    let (mut writer, fail) = armed_to_fail(&sandbox, Step::ContentRename, Moment::Before);
    fail.store(true, Ordering::Relaxed);
    assert!(keep(&mut writer, b"more").is_err());
    assert!(read(&writer, Content::of(b"more")).is_none());
    assert!(matches!(
        commit(&mut writer, create_chat()),
        Err(CommitError::Rejected(_))
    ));
    fail.store(false, Ordering::Relaxed);
    keep(&mut writer, b"more").unwrap();
    commit(&mut writer, stop("run")).unwrap();
    writer.close().unwrap();
    assert_eq!(sandbox.state(), Some(State::Clean));
}

#[test]
fn any_failure_before_the_clean_marker_is_published_leaves_it_open() {
    let close = |index: Option<usize>| {
        let sandbox = Sandbox::new();
        let closing = Arc::new(Mutex::new(None::<Vec<(Step, Moment)>>));
        let seen = closing.clone();
        let disk = with_hook(Box::new(move |step, moment| {
            let mut seen = seen.lock().unwrap();
            let Some(events) = seen.as_mut() else {
                return Ok(());
            };
            events.push((step, moment));
            if Some(events.len() - 1) == index {
                return Err(injected());
            }
            Ok(())
        }));
        let mut writer = sandbox.store.create_on(&scope("one"), disk).unwrap();
        start_edit(&mut writer);
        // Settled but not synced, so that closing syncs and removes it.
        commit(&mut writer, record("run", "e1")).unwrap();
        *closing.lock().unwrap() = Some(Vec::new());
        let result = writer.close();
        let events = closing.lock().unwrap().take().unwrap();
        (sandbox, result, events)
    };

    let (sandbox, result, events) = close(None);
    result.unwrap();
    let writer = sandbox.open('b');
    assert!(!is_held(&writer));
    assert_eq!(journaled(&writer), [""; 0]);
    let steps: Vec<Step> = events
        .iter()
        .filter(|(_, moment)| *moment == Moment::After)
        .map(|(step, _)| *step)
        .collect();
    assert_eq!(steps, [
        Step::ContentSync,
        Step::LogSync,
        Step::Commit,
        Step::Checkpoint,
        Step::Directory,
        Step::MarkerWrite,
        Step::MarkerRename,
        Step::MarkerDirectory,
    ]);

    let published = events
        .iter()
        .position(|event| *event == (Step::MarkerRename, Moment::After))
        .unwrap();
    for index in 0..events.len() {
        let (sandbox, result, _) = close(Some(index));
        assert!(result.is_err(), "event {index}");
        // After the rename the marker is clean, and everything it vouches for
        // was synced before. Only its own sync is in doubt.
        assert_eq!(
            is_held(&sandbox.open('b')),
            index < published,
            "event {index}"
        );
    }
}

#[test]
fn a_viewer_reading_old_state_keeps_the_marker_open() {
    let sandbox = Sandbox::crashed();
    let mut writer = sandbox.open('a');
    let viewer = sandbox.store.view(&scope("one"), NOW).unwrap();
    let reading = viewer.begin_reading();
    commit(&mut writer, not_done("run", "e1")).unwrap();
    writer.stop_waiting();
    assert!(matches!(writer.close(), Err(Error::CheckpointIncomplete)));
    drop(reading);
    assert_eq!(sandbox.state(), Some(State::Open));
}

#[test]
fn a_viewer_neither_waits_for_a_commit_nor_sees_half_of_one() {
    let sandbox = Sandbox::crashed();
    let mut writer = sandbox.open('a');
    let viewer = sandbox.store.view(&scope("one"), NOW).unwrap();
    viewer.stop_waiting();
    let target = Target::Run(id("run"));
    let before = viewer.load(&target).unwrap();
    writer.while_writing(&stop("run"), || {
        assert_eq!(viewer.load(&target).unwrap(), before);
        // Opening another does not wait either.
        let other = sandbox.store.view(&scope("one"), NOW).unwrap();
        assert_eq!(other.load(&target).unwrap(), before);
    });
    commit(&mut writer, stop("run")).unwrap();
    assert_ne!(viewer.load(&target).unwrap(), before);
    assert_eq!(viewer.load(&target).unwrap(), writer.load(&target).unwrap());
}

#[test]
fn a_long_log_moves_into_the_database_without_closing() {
    let sandbox = Sandbox::crashed();
    let mut writer = sandbox.open('a');
    let log = sandbox.files().log;
    let mut longest = 0;
    for number in 0..600 {
        commit(&mut writer, Transition::CreateConversation {
            conversation: id(&format!("chat-{number}")),
        })
        .unwrap();
        longest = longest.max(fs::metadata(&log).unwrap().len());
    }
    assert!(longest > 2 * 1024 * 1024, "{longest}");
    assert!(longest < 5 * 1024 * 1024, "{longest}");
    assert_eq!(writer.conversations().unwrap().len(), 601);
}
