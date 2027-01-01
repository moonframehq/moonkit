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
        job.close(Status::Completed);
        store.insert(job)?;
    }
    assert_eq!(store.entries.len(), MAX_ENTRIES);
    assert_eq!(store.entries[0].id, "0");
    assert!(!store.entries.iter().any(|e| e.id == "1"));
    store.entries[1].finished = Some(1);
    store.prune();
    assert_eq!(store.entries.len(), MAX_ENTRIES - 1);
    assert!(store.entries[0].stop.is_some());
    store.insert(new(100))?;
    assert_eq!(store.insert(new(101)), Err(Limit::Running));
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
    assert!(store.entries[0].status == Status::Interrupted);
    let (_, interrupted) = Store::open(path.clone(), "first", lock.clone())?;
    assert_eq!(interrupted, 0);
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o644))?;
    assert!(Store::open(path, "first", lock).is_err());
    Ok(())
}
