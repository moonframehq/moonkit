use {
    super::*,
    crate::worker::{effects::Effects, session::OpenMode},
    std::fs,
};

fn session(dir: &Path) -> anyhow::Result<Session> {
    let path = dir.join("private/session.json");
    private_file::prepare(&path)?;
    let effects = Effects::open(&path, Arc::new(tempfile::tempfile()?), OpenMode::New)
        .map_err(|_| anyhow::anyhow!("open"))?;
    // A pre-log session, including a checkpoint used by the recovery journal.
    // Parsing and replay must agree even for a non-canonical UUID spelling.
    let bytes = serde_json::to_vec(&serde_json::json!({
        "version": 1, "cwd": dir, "checkpoint": "ABCDEF0123456789ABCDEF0123456789",
        "history": [ChatMessage::user("first"), ChatMessage::assistant("answer")]
    }))?;
    fs::write(&path, &bytes)?;
    Ok(Session {
        state: State::read_log(&path, &bytes, dir)?,
        path,
        effects: Arc::new(effects),
        resumed: true,
        sync_after_reply: false,
        id: "session".into(),
        profile: "simple",
        servers: vec![],
        builtins: None,
        jobs: None,
        circuits: Default::default(),
        circuit_revision: None,
    })
}

fn plan(state: &mut State) -> anyhow::Result<Plan> {
    let pending = state.header();
    state
        .append_plan(&pending)
        .ok_or_else(|| anyhow::anyhow!("no append plan"))
}

fn followup(state: &State) -> Vec<ChatMessage> {
    let mut next = state.history.as_ref().clone();
    next.push(ChatMessage::user("next\n\u{1e}🪐"));
    next.push(ChatMessage::assistant("answer"));
    next
}

#[tokio::test]
async fn appends_resume_from_legacy_snapshots_and_fold_into_the_next_snapshot() -> anyhow::Result<()>
{
    let dir = tempfile::tempdir()?;
    let mut session = session(dir.path())?;
    for i in 1..=3 {
        let previous = fs::read(&session.path)?;
        let generation = session.state.checkpoint.clone();
        let next = followup(&session.state);
        let publishing = OnceLock::new();
        let result = plan(&mut session.state)?
            .apply(&mut session, next, &publishing)
            .await?;
        assert!(matches!(result, Append::Saved));
        assert!(publishing.get().is_some());
        let bytes = fs::read(&session.path)?;
        assert!(bytes.starts_with(&previous));
        assert!(serde_json::from_slice::<State>(&bytes).is_err());
        let resumed = State::read_log(&session.path, &bytes, dir.path())?;
        assert_eq!(resumed.cursor.records, i);
        assert_eq!(resumed.history, session.state.history);
        assert_ne!(resumed.checkpoint, generation);
        assert_eq!(resumed.checkpoint, session.state.checkpoint);
        session.state = resumed;
    }
    let mut next = session.state.clone();
    next.title = Some("updated".into());
    session
        .save(next)
        .await
        .map_err(|_| anyhow::anyhow!("save"))?;
    let snapshot: State = serde_json::from_slice(&fs::read(session.path)?)?;
    assert_eq!(snapshot.history, session.state.history);
    assert_eq!(snapshot.title.as_deref(), Some("updated"));
    assert_eq!(session.state.cursor.records, 0);
    Ok(())
}

#[test]
fn torn_tail_recovers_only_complete_turns_and_can_be_retried() -> anyhow::Result<()> {
    let dir = tempfile::tempdir()?;
    let mut s = session(dir.path())?;
    let next = followup(&s.state);
    let first = plan(&mut s.state)?;
    let bytes = first.encode(&next, Uuid::new_v4()).unwrap();
    first.write(&s.path, &bytes)?;
    let committed = fs::read(&s.path)?;
    s.state = State::read_log(&s.path, &committed, dir.path())?;
    let next = followup(&s.state);
    let second = plan(&mut s.state)?;
    let bytes = second.encode(&next, Uuid::new_v4()).unwrap();
    for cut in [1, 2, bytes.len() / 2, bytes.len() - 1] {
        let torn = [committed.as_slice(), &bytes[..cut]].concat();
        fs::write(&s.path, &torn)?;
        assert!(State::read_log(&s.path, &torn, &dir.path().join("other")).is_err());
        assert_eq!(fs::read(&s.path)?, torn);
        let recovered = State::read_log(&s.path, &torn, dir.path())?;
        assert_eq!(recovered.checkpoint, s.state.checkpoint);
        assert_eq!(recovered.history, s.state.history);
        assert_eq!(fs::read(&s.path)?, committed);
    }
    second.write(&s.path, &bytes)?;
    let resumed = State::read_log(&s.path, &fs::read(&s.path)?, dir.path())?;
    assert_eq!(*resumed.history, next);
    Ok(())
}

#[test]
fn never_skip_corrupt_or_reordered_records() -> anyhow::Result<()> {
    let dir = tempfile::tempdir()?;
    let mut s = session(dir.path())?;
    let row = plan(&mut s.state)?
        .encode(&followup(&s.state), Uuid::new_v4())
        .unwrap();
    let base = fs::read(&s.path)?;
    for extra in [
        row.clone(),
        vec![RS, b'{', b'\n'],
        [vec![RS, b'{'], row.clone()].concat(),
    ] {
        let broken = [base.as_slice(), &row, &extra].concat();
        fs::write(&s.path, &broken)?;
        assert!(State::read_log(&s.path, &broken, dir.path()).is_err());
        assert_eq!(fs::read(&s.path)?, broken);
    }
    Ok(())
}

#[test]
fn checkpoints_required_for_changed_history_routes_tools_and_size_limits() -> anyhow::Result<()> {
    let dir = tempfile::tempdir()?;
    let mut s = session(dir.path())?;
    let mut candidate = plan(&mut s.state)?;
    let mut next = followup(&s.state);
    next[0] = ChatMessage::user("redacted");
    assert!(candidate.encode(&next, Uuid::new_v4()).is_none());
    next = followup(&s.state);
    next.push(ChatMessage::user("a".repeat(MAX_RECORD)));
    assert!(candidate.encode(&next, Uuid::new_v4()).is_none());
    candidate.cursor.size = MAX_HISTORY;
    assert!(
        candidate
            .encode(&followup(&s.state), Uuid::new_v4())
            .is_none()
    );
    let mut pending = s.state.header();
    pending.history_scope = Some("different account".into());
    assert!(s.state.append_plan(&pending).is_none());
    assert!(s.state.append_plan(&s.state).is_none());
    s.state.interrupted = true;
    assert!(plan(&mut s.state).is_err());
    s.state.interrupted = false;
    s.state.cursor.records = MAX_RECORDS;
    assert!(plan(&mut s.state).is_err());
    Ok(())
}

#[tokio::test]
async fn unexpected_write_stops_worker_without_publishing_in_memory() -> anyhow::Result<()> {
    let dir = tempfile::tempdir()?;
    let mut s = session(dir.path())?;
    let old = s.state.history.clone();
    let next = followup(&s.state);
    let candidate = plan(&mut s.state)?;
    File::options()
        .append(true)
        .open(&s.path)?
        .write_all(&[RS])?;
    let disk = fs::read(&s.path)?;
    assert!(
        candidate
            .apply(&mut s, next, &OnceLock::new())
            .await
            .is_err()
    );
    assert!(s.effects.durability.failed());
    assert_eq!(old, s.state.history);
    assert_eq!(fs::read(&s.path)?, disk);
    Ok(())
}
