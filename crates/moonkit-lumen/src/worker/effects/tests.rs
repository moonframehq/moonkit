use {super::*, serde_json::json};

#[test]
fn invalid_or_missing_marker_cannot_resume_the_paused_session() -> anyhow::Result<()> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("private/chat.json");
    let paused = path.with_extension("paused");
    let marker = path.with_extension("pending");
    private_file::prepare(&paused)?;
    let lock = Arc::new(tempfile::tempfile()?);
    let open = || Effects::open(&path, lock.clone(), OpenMode::Resume);
    assert!(open().is_err());
    private_file::prepare(&marker)?;
    let valid = r#"[{"tool":"edit_file","path":"file"}]"#;
    for invalid in ["[]", "invalid", r#"[{"tool":"edit_file","content":"x"}]"#] {
        fs::write(&marker, invalid)?;
        assert!(open().is_err());
    }
    fs::write(&marker, format!("{valid}{}", " ".repeat(LIMIT)))?;
    assert!(open().is_err());
    fs::write(&marker, valid)?;
    let effects = open().map_err(|_| anyhow::anyhow!("valid record rejected"))?;
    assert_eq!(effects.current_path(), paused);
    let detached = effects.lease.clone();
    assert!(!effects.can_checkpoint());
    drop(detached);
    effects
        .batch
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .outstanding = 1;
    assert!(!effects.can_checkpoint());
    effects.returned();
    assert!(effects.can_checkpoint());
    drop(effects);

    // Kill after a completed checkpoint has been renamed into place,
    // before either old sidecar has been removed.
    private_file::prepare(&path)?;
    let saved = open().map_err(|_| anyhow::anyhow!("checkpoint rejected"))?;
    assert!(saved.warning().is_none());
    saved.remove_stale();
    assert!(path.exists() && !paused.exists() && !marker.exists());
    Ok(())
}

#[test]
fn marker_omits_external_arguments_and_excludes_read_only_tools() -> anyhow::Result<()> {
    let mut call = ToolCall {
        id: "private-id".into(),
        name: "mcp__fixture__operation".into(),
        arguments: json!({"path":"sensitive","body":"private"}),
        metadata: None,
        argument_diagnostic: None,
    };
    assert_eq!(
        serde_json::to_value(Action::from_call(&call))?,
        json!({"tool":"mcp__fixture__operation","path":null})
    );
    call.name = "read_file".into();
    assert!(Action::from_call(&call).is_none());
    Ok(())
}

#[tokio::test]
async fn competing_publications_preserve_both_actions_before_dispatch() -> anyhow::Result<()> {
    use std::sync::atomic::{AtomicUsize, Ordering};
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("private/chat.json");
    private_file::prepare(&path)?;
    let lock = Arc::new(tempfile::tempfile()?);
    let effects =
        Effects::open(&path, lock, OpenMode::Resume).map_err(|_| anyhow::anyhow!("open"))?;
    let staged = tokio::sync::Barrier::new(2);
    let checks = AtomicUsize::new(0);
    let check = || async {
        if checks.fetch_add(1, Ordering::Relaxed) < 2 {
            staged.wait().await;
        }
        Ok(())
    };
    let action = |tool: &str| Action {
        tool: tool.into(),
        path: None,
    };
    let (one, two) = tokio::join!(
        effects.publish(action("mcp__first"), check),
        effects.publish(action("mcp__second"), check)
    );
    assert!(one.is_ok() && two.is_ok());
    drop((one, two));
    let actions: Vec<Action> = serde_json::from_slice(&fs::read(&effects.marker)?)?;
    let mut names: Vec<_> = actions.iter().map(|a| a.tool.as_str()).collect();
    names.sort_unstable();
    assert_eq!(names, ["mcp__first", "mcp__second"]);
    effects.returned();
    assert!(!effects.can_checkpoint());
    effects.returned();
    assert!(effects.can_checkpoint());
    Ok(())
}

#[test]
fn recovery_sync_failure_requires_reopening_the_published_checkpoint() -> anyhow::Result<()> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("private/chat.json");
    for (ext, data) in [
        ("paused", "checkpoint"),
        ("pending", r#"[{"tool":"edit_file","path":"x"}]"#),
    ] {
        private_file::prepare(&path.with_extension(ext))?;
        fs::write(path.with_extension(ext), data)?;
    }
    let lock = Arc::new(tempfile::tempfile()?);
    let mut effects = Effects::open(&path, lock.clone(), OpenMode::Resume)
        .map_err(|_| anyhow::anyhow!("open"))?;
    effects.durability = Arc::new(Durability::failing());
    assert!(effects.acknowledge().is_err());
    assert!(effects.durability.failed());
    assert_eq!(fs::read_to_string(&path)?, "checkpoint");
    let resumed =
        Effects::open(&path, lock, OpenMode::Resume).map_err(|_| anyhow::anyhow!("resume"))?;
    assert!(!resumed.pending());
    Ok(())
}
