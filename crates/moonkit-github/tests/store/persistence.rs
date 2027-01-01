use {super::*, serde_json::Value};

fn saved() -> Result<Value> {
    let mut cache = Cache::default();
    cache.observe(report(NOW), NEXT)?;
    cache.invalidate(&key(), NEXT)?;
    claim(&mut cache, NEXT)?;
    cache.record_limit(
        key().scope.account(),
        Limit::Primary(API, Quota {
            limit: 100,
            remaining: 90,
            reset: RESET,
        }),
        NOW,
    )?;
    Ok(serde_json::from_slice(&cache.encode()?)?)
}

#[test]
fn original_v1_cache_without_receipts_or_boundary_proofs_remains_readable() -> Result<()> {
    let mut old = saved()?;
    old["entries"][0]["claim"] = Value::Null;
    old["entries"][0]["invalidated"] = Value::Null;
    old.as_object_mut().unwrap().remove("limits_at");
    let entry = old["entries"][0].as_object_mut().unwrap();
    entry.remove("received");
    entry.remove("at_cutoff");
    let mut c = Cache::decode(&serde_json::to_vec(&old)?)?;
    assert_eq!(c.begin(&key(), API, &[], NOW, NEXT)?, Refresh::Fresh);
    assert_eq!(
        c.budget(key().scope.account(), API, NEXT)
            .quota
            .unwrap()
            .remaining,
        90
    );
    Ok(())
}

#[test]
fn invalid_saved_data_is_rejected_without_replacing_the_file_or_database_rows() -> Result<()> {
    for (path, bad) in [
        ("/generation", u64::MAX.into()),
        ("/entries/0/claim/expires", i64::MAX.into()),
        ("/entries/0/claim/expires", RESET.0.into()),
        ("/entries/0/invalidated/Pending", i64::MAX.into()),
        ("/limits/0/1/Primary/1/limit", 0.into()),
        ("/limits/0/1/Primary/1/reset", i64::MAX.into()),
        ("/limits/0/1/Primary/1/remaining", 101.into()),
        (
            "/entries/0/snapshot/description/value",
            "a".repeat(256 * 1024 + 1).into(),
        ),
        ("/entries/0/snapshot/checks/observed", NEXT.0.into()),
        ("/entries/0/snapshot/review/source", "".into()),
        (
            "/entries/0/snapshot/checks/value/Complete/0/name",
            "x".repeat(513).into(),
        ),
        (
            "/entries/0/snapshot/summary/value/updated_at",
            i64::MAX.into(),
        ),
    ] {
        let mut data = saved()?;
        *data.pointer_mut(path).unwrap() = bad;
        let bytes = serde_json::to_vec(&data)?;
        assert!(Cache::decode(&bytes).is_err(), "{path}");
        #[cfg(feature = "json")]
        {
            let dir = tempfile::tempdir()?;
            let file = dir.path().join("github.json");
            std::fs::write(&file, &bytes)?;
            let store = moonkit_github::JsonStore::open(dir.path())?;
            assert!(store.transaction(|_| Ok(())).is_err(), "{path}");
            assert_eq!(std::fs::read(file)?, bytes);
        }
        #[cfg(feature = "sqlite")]
        {
            let dir = tempfile::tempdir()?;
            let db = dir.path().join("github.db");
            let store = moonkit_github::SqliteStore::open(&db)?;
            let conn = rusqlite::Connection::open(&db)?;
            let row = data["entries"].as_array_mut().unwrap().pop().unwrap();
            let expected = [serde_json::to_vec(&data)?, serde_json::to_vec(&row)?];
            for (i, bytes) in expected.iter().enumerate() {
                conn.execute(
                    "INSERT INTO moonkit_github VALUES (?, ?)",
                    (i as i64, bytes),
                )?;
            }
            assert!(store.transaction(|_| Ok(())).is_err(), "{path}");
            for (i, bytes) in expected.iter().enumerate() {
                let stored: Vec<u8> = conn.query_row(
                    "SELECT data FROM moonkit_github WHERE slot = ?",
                    [i as i64],
                    |row| row.get(0),
                )?;
                assert_eq!(&stored, bytes);
            }
        }
    }
    Ok(())
}

#[cfg(all(unix, feature = "json"))]
#[test]
fn directory_open_failure_does_not_publish_a_json_claim() -> Result<()> {
    use std::{fs, os::unix::fs::PermissionsExt};
    let dir = tempfile::tempdir()?;
    let store = moonkit_github::JsonStore::open(dir.path())?;
    fs::set_permissions(dir.path(), fs::Permissions::from_mode(0o300))?;
    // Privileged processes can still open the directory.
    let blocked = fs::File::open(dir.path()).is_err();
    let result = store.transaction(|c| claim(c, NOW));
    fs::set_permissions(dir.path(), fs::Permissions::from_mode(0o700))?;
    if blocked {
        assert!(
            matches!(result, Err(Error::Io(e)) if e.kind() == std::io::ErrorKind::PermissionDenied)
        );
        store.transaction(|c| claim(c, NOW))?;
    } else {
        result?;
    }
    Ok(())
}

#[cfg(all(unix, feature = "sqlite"))]
#[test]
fn opening_another_sqlite_handle_keeps_the_parent_write_lock() -> Result<()> {
    use {
        moonkit_github::SqliteStore,
        std::{env, process::Command, time::Duration},
    };
    const CHILD: &str = "MOONKIT_GITHUB_LOCK_PROBE";
    if let Some(path) = env::var_os(CHILD) {
        let conn = rusqlite::Connection::open(path)?;
        conn.busy_timeout(Duration::ZERO)?;
        let contender = SqliteStore::new(conn)?;
        let result = contender.transaction(|c| claim(c, NOW));
        assert!(
            matches!(result, Err(Error::Sqlite(ref e)) if e.sqlite_error_code() == Some(rusqlite::ErrorCode::DatabaseBusy)),
            "{result:?}"
        );
        return Ok(());
    }
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("shared.db");
    let parent = SqliteStore::open(&path)?;
    let lease = parent.transaction(|c| {
        let lease = claim(c, NOW)?;
        let _other = SqliteStore::open(&path)?;
        let child = Command::new(env::current_exe()?)
            .args([
                "--exact",
                "persistence::opening_another_sqlite_handle_keeps_the_parent_write_lock",
            ])
            .env(CHILD, &path)
            .output()?;
        assert!(
            child.status.success() && String::from_utf8_lossy(&child.stdout).contains("1 passed"),
            "{child:?}"
        );
        Ok(lease)
    })?;
    SqliteStore::open(path)?.transaction(|c| {
        assert_eq!(
            c.begin(&key(), API, &[], NOW, NOW)?,
            Refresh::InFlight(lease.expires())
        );
        Ok(())
    })
}

// Written by 0d95b66 after a full Open report followed by a summary-only update.
#[test]
fn legacy_details_without_revision_proof_are_due_even_after_another_restart() -> Result<()> {
    for (bytes, field) in [
        (include_str!("v1-draft.json"), Field::Review),
        (include_str!("v1-updated.json"), Field::CompleteChecks),
    ] {
        let cache = Cache::decode(bytes.as_bytes())?;
        let mut cache = Cache::decode(&cache.encode()?)?;
        assert_eq!(cache.begin(&key(), API, &[], NOW, NEXT)?, Refresh::Fresh);
        assert!(!cache.get(&key(), NEXT).unwrap().covers(&[field], NOW));
        assert!(matches!(
            cache.begin(&key(), API, &[field], NOW, NEXT)?,
            Refresh::Fetch(_)
        ));
    }
    Ok(())
}

#[cfg(all(unix, feature = "sqlite"))]
#[test]
fn sqlite_paths_are_literal_private_files_even_for_special_names() -> Result<()> {
    use {
        moonkit_github::SqliteStore,
        std::{env, fs, os::unix::fs::PermissionsExt, process::Command},
    };
    const CHILD: &str = "MOONKIT_GITHUB_PATH_PROBE";
    if env::var_os(CHILD).is_some() {
        for name in [":memory:", "file:cache.db", "file:test?mode=memory"] {
            SqliteStore::open(name)?.transaction(|c| c.observe(report(NOW), NOW))?;
            let file = fs::metadata(name)?;
            assert!(file.len() > 0);
            assert_eq!(file.permissions().mode() & 0o077, 0);
            assert!(SqliteStore::open(name)?.transaction(|c| Ok(c.get(&key(), NEXT).is_some()))?);
        }
        assert!(!std::path::Path::new("cache.db").exists());
        return Ok(());
    }
    let dir = tempfile::tempdir()?;
    let child = Command::new(env::current_exe()?)
        .args([
            "--exact",
            "persistence::sqlite_paths_are_literal_private_files_even_for_special_names",
        ])
        .current_dir(dir.path())
        .env(CHILD, "1")
        .output()?;
    assert!(
        child.status.success() && String::from_utf8_lossy(&child.stdout).contains("1 passed"),
        "{child:?}"
    );
    Ok(())
}

#[cfg(feature = "sqlite")]
#[test]
fn sqlite_checks_all_slot_lengths_and_types_before_decoding_any_payload() -> Result<()> {
    use moonkit_github::SqliteStore;
    const MIB: i64 = 1024 * 1024;
    for lengths in [&[33 * MIB][..], &[16 * MIB, 17 * MIB]] {
        let conn = rusqlite::Connection::open_in_memory()?;
        conn.execute_batch(
            "CREATE TABLE moonkit_github(slot INTEGER PRIMARY KEY, data BLOB NOT NULL)",
        )?;
        for (slot, length) in lengths.iter().enumerate() {
            conn.execute(
                "INSERT INTO moonkit_github VALUES (?, zeroblob(?))",
                (slot as i64, length),
            )?;
        }
        let store = SqliteStore::new(conn)?;
        assert!(matches!(
            store.transaction(|_| Ok(())),
            Err(Error::Capacity)
        ));
    }
    let conn = rusqlite::Connection::open_in_memory()?;
    conn.execute_batch(
        "CREATE TABLE moonkit_github(slot INTEGER PRIMARY KEY, data BLOB NOT NULL);
        INSERT INTO moonkit_github VALUES (0, 'text')",
    )?;
    assert!(matches!(
        SqliteStore::new(conn)?.transaction(|_| Ok(())),
        Err(Error::Invalid(_))
    ));
    Ok(())
}

#[test]
fn legacy_leases_and_webhooks_are_bounded_by_the_readers_clock() -> Result<()> {
    let mut data = saved()?;
    let entry = &mut data["entries"][0];
    entry["claim"].as_object_mut().unwrap().remove("issued");
    entry["claim"]["expires"] = RESET.0.into();
    let mut cache = Cache::decode(&serde_json::to_vec(&data)?)?;
    assert_eq!(
        cache.begin(&key(), API, &[], NOW, NOW)?,
        Refresh::Paused(NEXT)
    );
    let lease = claim(&mut cache, NEXT)?;
    assert!(cache.finish(&lease, report(NEXT), NEXT)?);
    data["entries"][0]["invalidated"]["Pending"] = (NEXT.0 + 300_001).into();
    let mut cache = Cache::decode(&serde_json::to_vec(&data)?)?;
    assert!(matches!(
        cache.begin(&key(), API, &[], NOW, NEXT),
        Err(Error::Invalid(_))
    ));
    cache.forget_scope(&key().scope);
    claim(&mut cache, NEXT)?;
    Ok(())
}
