use {
    super::support::*,
    crate::{Error, SqliteStore, marker::State},
    moonkit_lumen::durable::{
        Addition, CommitError, Content, Ending, Head, OpenError, Payload, Replay, SessionId,
        SessionScope, Store, StoreReader, StoreWriter, Target, Transition,
    },
    rusqlite::{Connection, config::DbConfig},
    std::{
        collections::BTreeSet,
        fs,
        io::{self, Write},
    },
    tempfile::TempDir,
};

/// Change a closed database by hand, keeping the log's files.
fn edit(sandbox: &Sandbox, sql: &str) {
    let db = Connection::open(sandbox.files().database).unwrap();
    db.set_db_config(DbConfig::SQLITE_DBCONFIG_NO_CKPT_ON_CLOSE, true)
        .unwrap();
    db.execute_batch(sql).unwrap();
}

#[test]
fn an_unreadable_record_is_an_error_and_never_a_default() {
    for table in ["runs", "conversations", "receipts", "effects"] {
        for damage in ["'{}'", "'not json'", "record || 'x'"] {
            let sandbox = Sandbox::closed();
            edit(&sandbox, &format!("UPDATE {table} SET record = {damage}"));
            let writer = sandbox.open('a');
            let viewer = sandbox.store.view(&scope("one"), NOW).unwrap();
            let target = Target::Run(id("run"));
            for error in [writer.load(&target), viewer.load(&target)] {
                let error = error.unwrap_err();
                assert!(
                    matches!(&error, Error::UnreadableRecord { table: found, .. } if *found == table),
                    "{table}: {error:?}"
                );
            }
        }
        let sandbox = Sandbox::closed();
        edit(&sandbox, &format!("UPDATE {table} SET format = 2"));
        let error = sandbox.open('a').load(&Target::Run(id("run"))).unwrap_err();
        assert!(matches!(error, Error::UnknownFormat { found: 2, .. }));
    }
}

#[test]
fn an_unreadable_record_keeps_its_text_to_itself() {
    let sandbox = Sandbox::closed();
    edit(&sandbox, "UPDATE runs SET record = '\"private words\"'");
    let error = sandbox.open('a').load(&Target::Run(id("run"))).unwrap_err();
    assert!(matches!(error, Error::UnreadableRecord { line: 1, .. }));
    let mut told = format!("{error:?}");
    let mut next: Option<&dyn std::error::Error> = Some(&error);
    while let Some(error) = next {
        told.push_str(&error.to_string());
        next = error.source();
    }
    assert!(!told.contains("private"), "{told}");
}

#[test]
fn an_altered_submission_is_not_read_back() {
    let sandbox = Sandbox::closed();
    edit(
        &sandbox,
        "UPDATE submissions SET record = replace(record, 'text/plain', 'text/other')",
    );
    let found = sandbox.open('a').submission(&id("chat"), &id("p-run"));
    assert!(matches!(found, Err(Error::UnreadableRecord { .. })));
}

#[test]
fn a_session_without_its_own_record_does_not_open() {
    for (sql, missing) in [
        ("DELETE FROM session", true),
        ("UPDATE session SET record = '{}'", false),
    ] {
        let sandbox = Sandbox::closed();
        edit(&sandbox, sql);
        let error = sandbox.try_open('a').err().unwrap();
        let OpenError::Storage(error) = error else {
            panic!("{error:?}");
        };
        assert_eq!(matches!(error, Error::SessionMissing), missing);
    }
}

#[test]
fn scopes_never_share_or_leave_the_root() {
    let root = TempDir::new().unwrap();
    let store = SqliteStore::new(root.path(), None);
    let scope = |profile: &str, workspace: &str, session: &str| {
        let session: SessionId = id(session);
        let prefix = if cfg!(windows) {
            r"C:\"
        } else {
            "/"
        };
        store.path(&SessionScope::new(profile, format!("{prefix}{workspace}"), session).unwrap())
    };
    let paths = [
        scope("ab", "c", "d"),
        scope("a", "bc", "d"),
        scope("a", "b", "cd"),
        scope("a", "b", "CD"),
        scope("a", "b", "../../cd"),
        scope("../a", "b", "cd"),
        scope("a", "b", "/etc/passwd"),
        scope("a", "b", "session.db"),
    ];
    assert_eq!(paths.iter().collect::<BTreeSet<_>>().len(), paths.len());
    for path in paths {
        let below = path.strip_prefix(root.path()).unwrap();
        assert_eq!(below.components().count(), 2);
        let directory = below.parent().unwrap().to_str().unwrap();
        assert!(directory.bytes().all(|byte| byte.is_ascii_hexdigit()));
    }
}

#[test]
fn another_sessions_files_are_refused() {
    let sandbox = Sandbox::closed();
    let other = scope("two");
    fs::rename(
        sandbox.store.path(&scope("one")).parent().unwrap(),
        sandbox.store.path(&other).parent().unwrap(),
    )
    .unwrap();
    assert!(matches!(
        sandbox.store.open(&other, NOW),
        Err(OpenError::Storage(Error::WrongScope { .. }))
    ));
    assert!(matches!(
        sandbox.store.view(&other, NOW),
        Err(OpenError::Storage(Error::WrongScope { .. }))
    ));
}

#[test]
fn opening_removes_content_that_nothing_names() {
    let sandbox = Sandbox::crashed();
    let mut writer = sandbox.open('a');
    let extra = keep(&mut writer, b"extra").unwrap();
    let staged = writer.stage().unwrap();
    // As a killed process leaves it.
    std::mem::forget(staged);
    let directory = sandbox.files().content;
    fs::write(directory.join("notes.txt"), "someone else's").unwrap();
    drop(writer);
    // A view removes nothing.
    let viewer = sandbox.store.view(&scope("one"), NOW).unwrap();
    assert_eq!(read(&viewer, extra).unwrap().unwrap(), b"extra");
    assert_eq!(fs::read_dir(&directory).unwrap().count(), 4);

    let writer = sandbox.open('a');
    assert!(read(&writer, extra).is_none());
    assert_eq!(
        read(&writer, Content::of(ATTACHED)).unwrap().unwrap(),
        ATTACHED
    );
    assert_eq!(fs::read_dir(&directory).unwrap().count(), 2);
}

#[test]
fn a_copy_left_from_an_earlier_writer_cannot_remove_a_new_one() {
    let sandbox = Sandbox::crashed();
    let mut earlier = sandbox.open('a');
    let left = earlier.stage().unwrap();
    drop(earlier);
    let mut writer = sandbox.open('a');
    let mut staged = writer.stage().unwrap();
    staged.write_all(b"new").unwrap();
    drop(left);
    let content = writer.keep(staged).unwrap();
    assert_eq!(read(&writer, content).unwrap().unwrap(), b"new");
}

#[test]
fn damaged_content_is_never_read_as_whole_and_can_be_stored_again() {
    let content = Content::of(ATTACHED);
    for damage in [&b""[..], b"attached", b"detached bytes"] {
        let sandbox = Sandbox::crashed();
        let mut writer = sandbox.open('a');
        let stored = sandbox
            .files()
            .content
            .join(crate::content::name(content.sha256()));
        fs::write(&stored, damage).unwrap();
        let error = read(&writer, content).unwrap().unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::InvalidData);
        // One cut short counts as not stored.
        let target = Target::Submission {
            conversation: id("chat"),
            submission: id("p-run"),
            run: None,
            contents: vec![content],
        };
        let missing = writer.load(&target).unwrap().missing;
        assert_eq!(missing.is_empty(), damage.len() == ATTACHED.len());
        keep(&mut writer, ATTACHED).unwrap();
        assert_eq!(read(&writer, content).unwrap().unwrap(), ATTACHED);
    }
}

#[test]
fn closing_syncs_content_that_may_not_be_on_the_disk() {
    let remove = |sandbox: &Sandbox| {
        let name = crate::content::name(Content::of(ATTACHED).sha256());
        fs::remove_file(sandbox.files().content.join(name)).unwrap();
    };
    // Kept by this writer, and by one that crashed before syncing it. A file
    // that is gone cannot be synced, which shows that closing tries.
    let sandbox = Sandbox::new();
    let mut writer = sandbox.store.create(&scope("one")).unwrap();
    keep(&mut writer, ATTACHED).unwrap();
    remove(&sandbox);
    assert!(matches!(writer.close(), Err(Error::Io { .. })));
    assert_eq!(sandbox.state(), Some(State::Open));
    let sandbox = Sandbox::crashed();
    let writer = sandbox.open('a');
    remove(&sandbox);
    assert!(matches!(writer.close(), Err(Error::Io { .. })));
    // An orderly exit already synced it.
    let sandbox = Sandbox::closed();
    let writer = sandbox.open('a');
    remove(&sandbox);
    writer.close().unwrap();
}

#[test]
fn a_view_shows_one_commit_however_many_follow() {
    let sandbox = Sandbox::new();
    let mut writer = sandbox.store.create(&scope("one")).unwrap();
    keep(&mut writer, ATTACHED).unwrap();
    let reset = generation(&writer).reset();
    commit(&mut writer, create_chat()).unwrap();
    commit(&mut writer, admit(reset, "run")).unwrap();
    let before = session(&writer).session.commits;
    let viewer = sandbox.store.view(&scope("one"), NOW).unwrap();
    let writing = std::thread::spawn(move || {
        for attempt in 1..=1_000 {
            commit(&mut writer, begin("run", 0)).unwrap();
            commit(&mut writer, not_accepted("run", attempt)).unwrap();
        }
    });
    // Each attempt is two commits, so the session's count tells the run's.
    let mut looks = 0;
    while !writing.is_finished() || looks == 0 {
        let view = viewer.load(&Target::Run(id("run"))).unwrap();
        let attempts = u64::from(view.run.unwrap().attempts);
        assert_eq!((view.session.commits - before).div_ceil(2), attempts);
        looks += 1;
    }
    writing.join().unwrap();
}

#[test]
fn a_held_session_keeps_content_until_an_open_after_its_review() {
    for lose_database in [true, false] {
        let sandbox = Sandbox::crashed();
        let mut writer = sandbox.open('a');
        // Named by no record, as when a reset lost its submission.
        let extra = keep(&mut writer, b"extra").unwrap();
        std::mem::forget(writer.stage().unwrap());
        drop(writer);
        let files = sandbox.files();
        if lose_database {
            fs::remove_file(&files.database).unwrap();
        }
        let now = if lose_database {
            'a'
        } else {
            'b'
        };
        let kept = [(extra, &b"extra"[..]), (Content::of(ATTACHED), ATTACHED)];
        let all_there = |reader: &crate::SqliteWriter| {
            for (content, bytes) in kept {
                assert_eq!(read(reader, content).unwrap().unwrap(), bytes);
            }
        };

        // A crash and an orderly exit are no review.
        let writer = sandbox.open(now);
        assert!(is_held(&writer));
        all_there(&writer);
        // Only the unfinished file went.
        assert_eq!(fs::read_dir(&files.content).unwrap().count(), 2);
        drop(writer);
        let writer = sandbox.open(now);
        all_there(&writer);
        writer.close().unwrap();

        let mut writer = sandbox.open(now);
        assert!(is_held(&writer));
        all_there(&writer);
        commit(&mut writer, Transition::Release).unwrap();
        // The writer that released it still has everything.
        all_there(&writer);
        drop(writer);
        let writer = sandbox.open(now);
        assert!(!is_held(&writer));
        assert!(read(&writer, extra).is_none());
        let named = read(&writer, Content::of(ATTACHED));
        assert_eq!(named.is_none(), lose_database);
    }
}

#[test]
fn closing_a_held_session_syncs_the_content_it_kept() {
    let sandbox = Sandbox::crashed();
    let mut writer = sandbox.open('a');
    let extra = keep(&mut writer, b"extra").unwrap();
    drop(writer);
    let writer = sandbox.open('b');
    assert!(is_held(&writer));
    // A file that is gone cannot be synced, which shows that closing tries.
    let name = crate::content::name(extra.sha256());
    fs::remove_file(sandbox.files().content.join(name)).unwrap();
    assert!(matches!(writer.close(), Err(Error::Io { .. })));
    assert_eq!(sandbox.state(), Some(State::Open));
}

/// A session whose run `run` has one batch to end, closed in order.
fn with_a_settled_batch() -> Sandbox {
    let sandbox = Sandbox::new();
    let mut writer = sandbox.store.create(&scope("one")).unwrap();
    keep(&mut writer, ATTACHED).unwrap();
    let reset = generation(&writer).reset();
    for transition in [
        create_chat(),
        admit(reset, "run"),
        begin("run", 0),
        respond("run", 1, &["a"]),
        intend("run", "a", "e1", Replay::Allowed),
        record("run", "e1"),
    ] {
        commit(&mut writer, transition).unwrap();
    }
    writer.close().unwrap();
    sandbox
}

#[test]
fn an_entry_is_never_replaced() {
    let sandbox = with_a_settled_batch();
    // Where the next one goes, which no rule would let a writer do.
    edit(
        &sandbox,
        "INSERT INTO entries VALUES ('chat', 1, 1, '{}', 1, x'00ff')",
    );
    let mut writer = sandbox.open('a');
    let before = writer.load(&Target::Run(id("run"))).unwrap();
    let error = commit(&mut writer, advance("run", 0)).unwrap_err();
    assert!(matches!(error, CommitError::Storage(_)), "{error:?}");
    // Nothing of that commit is there, the forgotten result included.
    assert_eq!(writer.load(&Target::Run(id("run"))).unwrap(), before);
    assert_eq!(writer.kept(&id("run")).unwrap().len(), 1);
    drop(writer);
    let db = Connection::open(sandbox.files().database).unwrap();
    let payload = "SELECT payload FROM entries WHERE head = 1";
    let payload: Vec<u8> = db.query_row(payload, [], |row| row.get(0)).unwrap();
    assert_eq!(payload, [0, 255]);
}

#[test]
fn payloads_apart_from_their_header_are_stored_as_they_are() {
    let sandbox = with_a_settled_batch();
    let all: Vec<u8> = (0..=255).collect();
    let payload = Payload::new(u32::MAX, all.clone());
    let mut writer = sandbox.open('a');
    let Transition::Advance { run, head, .. } = advance("run", 0) else {
        panic!("not an advance");
    };
    commit(&mut writer, Transition::Advance {
        run,
        head,
        state: Some(payload.clone()),
        added: Some(Addition {
            head,
            entries: vec![payload.clone(), payload.clone()],
            log: bytes("log"),
            steering: Vec::new(),
        }),
    })
    .unwrap();
    let state = writer.checkpoint(&id("run")).unwrap().unwrap().state;
    assert_eq!(state, payload);
    let entries = writer.entries(&id("chat"), Head::default(), 9).unwrap();
    assert!(entries.iter().all(|entry| entry.history == payload));
    assert_eq!(entries.len(), 2);
    writer.close().unwrap();

    let db = Connection::open(sandbox.files().database).unwrap();
    for table in ["checkpoints", "entries"] {
        let sql = format!("SELECT payload_version, payload, instr(record, 'payload') FROM {table}");
        let found: (u32, Vec<u8>, u32) = db
            .query_row(&sql, [], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))
            .unwrap();
        assert_eq!(found, (u32::MAX, all.clone(), 0), "{table}");
    }
}

#[test]
fn an_unreadable_header_is_an_error_too() {
    for table in ["checkpoints", "entries", "kept"] {
        for (change, unknown) in [("record = '{}'", false), ("format = 2", true)] {
            let sandbox = with_a_settled_batch();
            if table == "entries" {
                let mut writer = sandbox.open('a');
                commit(&mut writer, advance("run", 0)).unwrap();
                writer.close().unwrap();
            }
            edit(&sandbox, &format!("UPDATE {table} SET {change}"));
            let writer = sandbox.open('a');
            let error = match table {
                "checkpoints" => writer.checkpoint(&id("run")).map(drop),
                "entries" => writer.entries(&id("chat"), Head::default(), 9).map(drop),
                _ => writer.kept(&id("run")).map(drop),
            }
            .unwrap_err();
            let is_expected = if unknown {
                matches!(&error, Error::UnknownFormat { table: found, found: 2 } if *found == table)
            } else {
                matches!(&error, Error::UnreadableRecord { table: found, .. } if *found == table)
            };
            assert!(is_expected, "{table}: {error:?}");
        }
    }
}

#[test]
fn a_deleted_conversation_leaves_nothing_kept() {
    let sandbox = with_a_settled_batch();
    let mut writer = sandbox.open('a');
    commit(&mut writer, advance("run", 0)).unwrap();
    commit(&mut writer, stop("run")).unwrap();
    let ending = Ending::Cancelled { added: None };
    let run = id("run");
    commit(&mut writer, Transition::Finish { run, ending }).unwrap();
    writer.close().unwrap();
    // The end of a batch forgets its records, so put one back.
    edit(
        &sandbox,
        "INSERT INTO kept VALUES ('run', 'a', 1, '{}', 1, x'00')",
    );
    let mut writer = sandbox.open('a');
    let conversation = id("chat");
    commit(&mut writer, Transition::DeleteConversation { conversation }).unwrap();
    assert!(writer.kept(&id("run")).unwrap().is_empty());
}

#[test]
fn evidence_is_stored_as_it_is_while_its_effect_is_open() {
    let sandbox = Sandbox::new();
    let mut writer = sandbox.store.create(&scope("one")).unwrap();
    let reset = generation(&writer).reset();
    let evidence = Payload::new(u32::MAX, (0..=255).collect::<Vec<u8>>());
    let mut intended = intend("run", "a", "e1", Replay::Never);
    let Transition::IntendTool { intent, .. } = &mut intended else {
        panic!("not an intent");
    };
    intent.evidence = evidence.clone();
    keep(&mut writer, ATTACHED).unwrap();
    for transition in [
        create_chat(),
        admit(reset, "run"),
        begin("run", 0),
        respond("run", 1, &["a"]),
        intended,
    ] {
        commit(&mut writer, transition).unwrap();
    }
    assert_eq!(writer.evidence(&id("e1")).unwrap(), Some(evidence));
    commit(&mut writer, record("run", "e1")).unwrap();
    assert_eq!(writer.evidence(&id("e1")).unwrap(), None);
    writer.close().unwrap();
}
