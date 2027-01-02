use super::*;

fn new(id: usize) -> Entry {
    Entry::new(id.to_string(), "choice".into(), CancellationToken::new())
}

#[test]
fn retention_never_evicts_a_live_task() -> anyhow::Result<()> {
    let root = tempfile::tempdir()?;
    let path = root.path().join("private/tasks.json");
    let lock = Arc::new(File::create(root.path().join("lock"))?);
    let (mut store, _) = Store::open(path, "session", lock)?;
    store.insert(new(0))?;
    for id in 1..=MAX_ENTRIES + 1 {
        let mut job = new(id);
        job.close(Outcome::Completed {
            text: "answer".into(),
            tokens: None,
        });
        store.insert(job)?;
    }
    assert_eq!(store.entries.len(), MAX_ENTRIES);
    assert_eq!(store.entries[0].id, "0");
    assert!(!store.entries.iter().any(|e| e.id == "1"));
    store.entries[1].state = State::Finished {
        at: 1,
        outcome: Outcome::Failed,
    };
    store.prune();
    assert_eq!(store.entries.len(), MAX_ENTRIES - 1);
    assert!(store.entries[0].stop().is_some());
    store.insert(new(100))?;
    assert!(matches!(store.insert(new(101)), Err(Limit::Running)));
    Ok(())
}

#[cfg(unix)]
#[test]
fn private_store_rejects_another_session_insecure_files_and_links() -> anyhow::Result<()> {
    use std::os::unix::fs::{PermissionsExt, symlink};
    let root = tempfile::tempdir()?;
    let path = root.path().join("private/tasks.json");
    let lock = Arc::new(File::create(root.path().join("lock"))?);
    private_file::prepare(&path)?;
    let bytes = serde_json::to_vec(&Saved {
        session: "first".into(),
        entries: vec![new(7)],
    })?;
    write(&path, &bytes)?;
    assert_eq!(path.metadata()?.permissions().mode() & 0o077, 0);
    assert!(Store::open(path.clone(), "other", lock.clone()).is_err());
    let link = path.with_file_name("link");
    symlink(&path, &link)?;
    assert!(Store::open(link.clone(), "first", lock.clone()).is_err());
    assert!(write(&link, &bytes).is_err());
    let (store, interrupted) = Store::open(path.clone(), "first", lock.clone())?;
    assert_eq!(interrupted, 1);
    assert!(store.entries[0].record().status == Status::Interrupted);
    let (_, interrupted) = Store::open(path.clone(), "first", lock.clone())?;
    assert_eq!(interrupted, 0);
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o644))?;
    assert!(Store::open(path, "first", lock).is_err());
    Ok(())
}

#[tokio::test]
async fn failed_insertion_at_capacity_preserves_the_result_and_its_position() -> anyhow::Result<()>
{
    let root = tempfile::tempdir()?;
    let path = root.path().join("private/tasks.json");
    let lock = Arc::new(File::create(root.path().join("lock"))?);
    let (mut store, _) = Store::open(path.clone(), "session", lock.clone())?;
    for id in 0..MAX_ENTRIES {
        let mut job = new(id);
        job.close(Outcome::Completed {
            text: id.to_string(),
            tokens: Some(1),
        });
        store.insert(job)?;
    }
    private_file::prepare(&path)?;
    let original = store.encode()?;
    store.save().await?;
    store.path = root.path().to_owned();
    assert!(matches!(
        store.start(new(99)).await,
        Err(StartError::Storage(_))
    ));
    assert_eq!(store.encode()?, original);
    store.path = path.clone();
    store.save().await?;
    let (resumed, _) = Store::open(path, "session", lock)?;
    assert_eq!(resumed.encode()?, original);
    assert_eq!(resumed.entries[0].completed(), Some(("0", Some(1))));
    Ok(())
}

#[test]
fn legacy_records_must_have_consistent_status_and_result_fields() -> anyhow::Result<()> {
    let mut saved = json!({"id":"job","choice":"model","started":1,"finished":2,
        "status":"completed","result":"reply","tokens":4});
    let restore = |value: &Value| Entry::restore(serde_json::from_value(value.clone())?, 3);
    assert_eq!(serde_json::to_value(restore(&saved)?)?, saved);
    saved["status"] = json!("running");
    assert!(restore(&saved).is_err());
    saved["status"] = json!("completed");
    saved["result"] = Value::Null;
    assert!(restore(&saved).is_err());
    saved["status"] = json!("failed");
    assert_eq!(restore(&saved)?.metadata()["tokens"], Value::Null);
    Ok(())
}
