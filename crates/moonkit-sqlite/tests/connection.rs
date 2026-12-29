#![cfg(feature = "connection")]
#![allow(clippy::unwrap_used)]

use {
    moonkit_sqlite::{
        CheckpointMode::{Passive, Truncate},
        Error, Retry, WalCheckpoint,
        WalRequest::{Direct, Probe, ProbeAndRetryOtherModes},
        WalStatus, checkpoint, checkpoint_truncate_nowait, enable_wal, is_busy,
    },
    rusqlite::{Connection, ErrorCode},
    std::{
        env, fs,
        hash::{BuildHasher, RandomState},
        path::PathBuf,
        time::Duration,
    },
};

// Own the whole directory so SQLite's journal, WAL and shared memory files
// are isolated too. Never open or remove an existing path on collision.
struct Database(PathBuf);

impl Database {
    fn new() -> Self {
        let id = RandomState::new().hash_one(std::process::id());
        let path = env::temp_dir().join(format!("moonkit-sqlite-{id:016x}"));
        let mut builder = fs::DirBuilder::new();
        #[cfg(unix)]
        std::os::unix::fs::DirBuilderExt::mode(&mut builder, 0o700);
        builder.create(&path).unwrap();
        Self(path)
    }

    fn open(&self) -> Connection {
        Connection::open(self.0.join("test.db")).unwrap()
    }
}

impl Drop for Database {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn once() -> Retry {
    Retry::fixed(Duration::ZERO, Duration::from_millis(10)).unwrap()
}

fn number(db: &Connection, pragma: &str) -> i64 {
    db.pragma_query_value(None, pragma, |row| row.get(0))
        .unwrap()
}

fn journal(db: &Connection) -> String {
    db.pragma_query_value(None, "journal_mode", |row| row.get(0))
        .unwrap()
}

#[test]
fn audited_startup_policies_preserve_connection_settings_on_first_open_and_reopen() {
    // Group stores with identical timing and probe choices. Keep the SQLite
    // timeout independent of the retry budget even when the two happen to match.
    for (request, busy, budget, first, cap) in [
        (Direct, 5, 10, 5, 5),                   // Activity
        (Probe, 5, 10, 5, 5),                    // Store
        (Probe, 10, 10, 10, 10), // Notes, MoonMail Store, Daemon, Push Relay, Traces
        (Probe, 5, 5, 10, 10),   // MoonMail Search, Orchestrator
        (Probe, 5, 10, 2, 20),   // Automate
        (Direct, 5, 5, 10, 10),  // Library
        (ProbeAndRetryOtherModes, 5, 5, 10, 10), // Memory
    ] {
        let retry = Retry::exponential(
            Duration::from_secs(budget),
            Duration::from_millis(first),
            Duration::from_millis(cap),
        )
        .unwrap();
        let file = Database::new();
        let reference = Database::new();
        for (before, sync, pages) in [("delete", 2, 0), ("wal", 1, 37)] {
            let db = file.open();
            let original = reference.open();
            for connection in [&db, &original] {
                assert_eq!(journal(connection), before);
                connection.busy_timeout(Duration::from_secs(busy)).unwrap();
                connection.pragma_update(None, "synchronous", sync).unwrap();
                connection
                    .pragma_update(None, "wal_autocheckpoint", pages)
                    .unwrap();
            }
            // The stores' uncontended path, run against a separate file.
            if request == Direct || journal(&original) != "wal" {
                match request {
                    Direct | Probe => original.pragma_update(None, "journal_mode", "WAL").unwrap(),
                    ProbeAndRetryOtherModes => {
                        let mode: String = original
                            .query_row("PRAGMA journal_mode = WAL", [], |row| row.get(0))
                            .unwrap();
                        assert_eq!(mode, "wal");
                    },
                }
            }
            assert_eq!(enable_wal(&db, request, retry).unwrap(), WalStatus::Enabled);
            assert_eq!(journal(&original), "wal");
            assert_eq!(journal(&db), journal(&original));
            for pragma in ["busy_timeout", "synchronous", "wal_autocheckpoint"] {
                assert_eq!(number(&db, pragma), number(&original, pragma), "{pragma}");
            }
        }
    }
}

#[test]
fn probe_skips_an_assignment_that_would_change_an_attached_database() {
    let main = Database::new();
    let other = Database::new();
    let db = main.open();
    db.pragma_update(None, "journal_mode", "WAL").unwrap();
    let path = other.0.join("other.db");
    db.execute("ATTACH ?1 AS other", [path.to_str().unwrap()])
        .unwrap();
    let attached = || {
        db.query_row("PRAGMA other.journal_mode", [], |row| {
            row.get::<_, String>(0)
        })
        .unwrap()
    };
    for request in [Probe, ProbeAndRetryOtherModes] {
        assert_eq!(
            enable_wal(&db, request, once()).unwrap(),
            WalStatus::Enabled
        );
        assert_eq!(attached(), "delete");
    }
    assert_eq!(enable_wal(&db, Direct, once()).unwrap(), WalStatus::Enabled);
    assert_eq!(attached(), "wal");
}

#[test]
fn memory_keeps_its_actual_mode_and_reports_no_wal_frames() {
    let db = Connection::open_in_memory().unwrap();
    for request in [Direct, Probe, ProbeAndRetryOtherModes] {
        assert_eq!(
            enable_wal(&db, request, once()).unwrap(),
            WalStatus::Other("memory".into())
        );
    }
    assert_eq!(checkpoint(&db, Passive).unwrap(), WalCheckpoint {
        busy: 0,
        log_frames: -1,
        checkpointed_frames: -1
    });
}

#[test]
fn a_zero_retry_budget_returns_the_original_busy_error_on_probe_or_assignment() {
    for lock in ["BEGIN EXCLUSIVE", "BEGIN IMMEDIATE"] {
        let file = Database::new();
        let owner = file.open();
        owner.execute_batch("CREATE TABLE data(x)").unwrap();
        let db = file.open();
        db.busy_timeout(Duration::ZERO).unwrap();
        owner.execute_batch(lock).unwrap();
        let Error::Sqlite(error) = enable_wal(&db, Probe, once()).unwrap_err() else {
            panic!("expected SQLite error")
        };
        assert_eq!(error.sqlite_error_code(), Some(ErrorCode::DatabaseBusy));
        assert!(is_busy(&error));
        owner.execute_batch("ROLLBACK").unwrap();
        assert_eq!(enable_wal(&db, Probe, once()).unwrap(), WalStatus::Enabled);
    }
}

#[test]
fn a_busy_probe_retries_after_the_competing_connection_unlocks() {
    let file = Database::new();
    let owner = file.open();
    owner
        .execute_batch("CREATE TABLE data(x); BEGIN EXCLUSIVE")
        .unwrap();
    let mut db = file.open();
    // Decline SQLite's own retry so the first probe returns SQLITE_BUSY.
    db.busy_handler(Some(move |_| {
        owner.execute_batch("ROLLBACK").unwrap();
        false
    }))
    .unwrap();
    let retry = Retry::fixed(Duration::from_secs(5), Duration::from_millis(5)).unwrap();
    assert_eq!(enable_wal(&db, Probe, retry).unwrap(), WalStatus::Enabled);
    assert_eq!(journal(&db), "wal");
}

#[test]
fn a_transaction_cannot_change_journal_mode_and_is_not_retryable() {
    let file = Database::new();
    let db = file.open();
    db.execute_batch("CREATE TABLE data(x); BEGIN; SELECT * FROM data")
        .unwrap();
    let Error::Sqlite(error) = enable_wal(&db, Probe, once()).unwrap_err() else {
        panic!("expected SQLite error")
    };
    assert!(!is_busy(&error));
    assert_eq!(journal(&db), "delete");
}

#[test]
fn a_pinned_snapshot_blocks_truncation_then_releasing_it_allows_a_clean_truncate() {
    let file = Database::new();
    let writer = file.open();
    enable_wal(&writer, Probe, once()).unwrap();
    writer
        .execute_batch(
            "PRAGMA wal_autocheckpoint=0; CREATE TABLE data(x); INSERT INTO data VALUES(1)",
        )
        .unwrap();
    let reader = file.open();
    reader.execute_batch("BEGIN; SELECT * FROM data").unwrap();
    writer.execute_batch("INSERT INTO data VALUES(2)").unwrap();

    writer.busy_timeout(Duration::ZERO).unwrap();
    let blocked = checkpoint(&writer, Truncate).unwrap();
    assert_eq!(blocked.busy, 1);
    assert!(blocked.log_frames > blocked.checkpointed_frames);
    let passive = checkpoint(&writer, Passive).unwrap();
    assert_eq!(passive.busy, 0);
    assert!(passive.checkpointed_frames > 0);
    assert_eq!(passive.remaining(), blocked.remaining());

    writer.busy_timeout(Duration::from_millis(137)).unwrap();
    assert_eq!(checkpoint_truncate_nowait(&writer).unwrap(), passive);
    assert_eq!(number(&writer, "busy_timeout"), 137);
    let wal = file.0.join("test.db-wal");
    assert!(wal.metadata().unwrap().len() > 0);
    reader.execute_batch("ROLLBACK").unwrap();
    assert_eq!(
        checkpoint_truncate_nowait(&writer).unwrap(),
        WalCheckpoint::default()
    );
    assert_eq!(number(&writer, "busy_timeout"), 137);
    assert_eq!(wal.metadata().unwrap().len(), 0);
    assert_eq!(
        reader
            .query_row("SELECT sum(x) FROM data", [], |row| row.get::<_, i64>(0))
            .unwrap(),
        3
    );
}

#[test]
fn a_local_write_lock_restores_timeout_even_when_both_checkpoints_fail() {
    let file = Database::new();
    let db = file.open();
    enable_wal(&db, Probe, once()).unwrap();
    db.busy_timeout(Duration::from_millis(261)).unwrap();
    db.execute_batch("BEGIN IMMEDIATE; CREATE TABLE data(x)")
        .unwrap();
    let Error::Sqlite(error) = checkpoint_truncate_nowait(&db).unwrap_err() else {
        panic!("expected SQLite error")
    };
    assert_eq!(error.sqlite_error_code(), Some(ErrorCode::DatabaseLocked));
    assert!(is_busy(&error));
    assert_eq!(number(&db, "busy_timeout"), 261);
}
