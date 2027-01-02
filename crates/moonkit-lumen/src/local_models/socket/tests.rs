use super::*;

#[tokio::test]
async fn a_cancelled_launcher_never_keeps_the_next_start_waiting() -> anyhow::Result<()> {
    let root = tempfile::tempdir()?;
    let path = root.path().join("start.lock");
    let first = File::create(&path)?;
    let _inherited = first.try_clone()?;
    let first = acquire_start(first).await?;
    let mut pending = Box::pin(acquire_start(File::open(&path)?));
    assert!(futures_util::poll!(&mut pending).is_pending());
    drop(pending);
    drop(first);
    let mut next = std::pin::pin!(acquire_start(File::open(&path)?));
    assert!(matches!(
        futures_util::poll!(&mut next),
        std::task::Poll::Ready(Ok(_))
    ));
    Ok(())
}

#[test]
fn a_cold_start_leaves_the_settings_store_private() -> anyhow::Result<()> {
    let root = tempfile::tempdir()?;
    let config = root.path().join("providers/simple");
    let paths = Paths::prepare(config.clone(), root.path().to_owned(), Profile::Simple)?;
    assert!(private_file::check_existing(&config.join("settings.lock"))?);
    assert!(!private_file::check_existing(
        &config.join("settings.json")
    )?);
    assert!(paths.socket().as_os_str().len() < 104);
    Ok(())
}

#[test]
fn local_helper_keeps_launch_policy_and_clears_private_environment() -> anyhow::Result<()> {
    crate::platform::tests::install_fixture()?;
    let child = helper_command(Path::new("fixture-executable"))?;
    let command = child.as_std();
    assert!(command.get_args().eq(["--sealed", "moltis-local-host"]));
    assert!(!command.get_envs().any(|(key, _)| key == "PRIVATE_FIXTURE"));
    Ok(())
}
