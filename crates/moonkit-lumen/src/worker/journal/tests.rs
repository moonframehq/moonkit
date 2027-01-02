use {super::*, anyhow::Context};

#[tokio::test]
async fn first_text_is_readable_while_its_flush_is_pending() -> anyhow::Result<()> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("private/session");
    private_file::prepare(&path)?;
    let journal = Journal::default();
    journal
        .start(&path, "id", Some("generation".into()), None)
        .await
        .map_err(|_| anyhow::anyhow!("start failed"))?;
    let first = journal.delta("first".into()).context("first delta")?;
    let segment = first.segment.clone();
    first.append()?;
    // No yield on this current-thread runtime. Recovery can already
    // read the header and text while the flush signal is still queued.
    assert_eq!(segment.dirty.capacity(), 0);
    let saved = fs::read_to_string(path.with_extension("turn"))?;
    let (line, text) = saved.split_once('\n').context("header")?;
    assert_eq!(serde_json::from_str::<Header>(line)?.session, "id");
    assert_eq!(text, "first");
    journal.discard(&path)?;
    Ok(())
}

#[cfg(unix)]
#[tokio::test]
async fn header_sync_failure_reaches_even_a_late_first_delta() -> anyhow::Result<()> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("turn");
    let segment = Segment::new(File::create(&path)?, path);
    // The file handle stays writable, but the directory sync must
    // fail even when the provider hasn't produced any text yet.
    dir.close()?;
    tokio::time::timeout(Duration::from_secs(3), segment.dirty.closed()).await?;
    let first = Delta {
        segment,
        text: "late".into(),
    };
    assert!(first.append().is_err());
    Ok(())
}

#[tokio::test]
async fn completed_turn_retires_queued_writes_and_pending_flushes() -> anyhow::Result<()> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("private/session");
    private_file::prepare(&path)?;
    let journal = Journal::default();
    journal
        .start(&path, "id", Some("old".into()), None)
        .await
        .map_err(|_| anyhow::anyhow!("start failed"))?;
    journal
        .delta("first".into())
        .context("first delta")?
        .append()?;
    journal
        .delta("second".into())
        .context("second delta")?
        .append()?;
    let queued = journal.delta("queued".into()).context("queued delta")?;
    let segment = queued.segment.clone();
    let before = segment.written.load(Ordering::Relaxed);
    journal.after_commit(&path)?;
    tokio::time::timeout(Duration::from_secs(1), segment.dirty.closed()).await?;
    queued.append()?;
    assert_eq!(segment.written.load(Ordering::Relaxed), before);
    assert!(!path.with_extension("turn").exists());
    Ok(())
}

#[tokio::test]
async fn bursts_are_bounded_and_cannot_cross_tool_checkpoint_files() -> anyhow::Result<()> {
    let dir = tempfile::tempdir()?;
    let one = dir.path().join("one");
    let two = dir.path().join("two");
    let first = Segment::new(File::create(&one)?, one.clone());
    let second = Segment::new(File::create(&two)?, two.clone());
    Delta::append_batch(
        [
            Delta {
                segment: first.clone(),
                text: "a".repeat(TEXT_LIMIT - 1),
            },
            Delta {
                segment: first.clone(),
                text: "🪐".into(),
            },
            Delta {
                segment: second.clone(),
                text: "new".into(),
            },
            Delta {
                segment: second,
                text: " bytes".into(),
            },
        ]
        .into_iter(),
    )?;
    Delta {
        segment: first,
        text: "past the cap".into(),
    }
    .append()?;
    let bounded = fs::read_to_string(&one)?;
    assert_eq!(bounded.len(), TEXT_LIMIT - 1 + TRUNCATED.len());
    assert!(bounded.ends_with(TRUNCATED));
    assert_eq!(fs::read_to_string(two)?, "new bytes");
    Ok(())
}
