use {super::*, crate::providers::credentials::Store};

fn host(root: &Path, profile: &str) -> Host {
    Host {
        profile: profile.into(),
        dir: root.join(profile),
        store: Store::File,
    }
}

// A second process has its own memory and runner. A request for the
// locked instance must still fail even when other slots are available.
#[test]
fn competing_helper_processes() -> anyhow::Result<()> {
    const ROOT: &str = "SHEPRD_TEST_SHARED_PROBES";
    const INSTANCE: &str = "SHEPRD_TEST_PROBE_INSTANCE";
    const ID: &str = "6f4c127d-3ab0-4c63-9f11-2bf4b8109422";
    if let Some(root) = std::env::var_os(ROOT) {
        let root = Path::new(&root);
        let instance = std::env::var(INSTANCE)?;
        assert!(matches!(
            Permit::reserve(&host(root, "sheprd"), &instance, 0, [0; 32]),
            Err(Error::Busy)
        ));
        fs::write(root.join("checked"), b"ok")?;
        return Ok(());
    }
    let temp = tempfile::tempdir()?;
    let root = temp.path();
    let check = |instance: &str| -> anyhow::Result<()> {
        let status = crate::platform::command(std::env::current_exe()?)
            .args([
                "--exact",
                "providers::limits::tests::competing_helper_processes",
            ])
            .env(ROOT, root)
            .env(INSTANCE, instance)
            .status()?;
        assert!(status.success());
        fs::remove_file(root.join("checked"))?;
        Ok(())
    };
    let sheprd = host(root, "sheprd");
    let first = Permit::reserve(&sheprd, ID, 0, [0; 32])?;
    check(ID)?;
    let simple = host(root, "simple");
    let mut rest = Vec::new();
    for _ in 1..PARALLEL {
        rest.push(Permit::reserve(
            &simple,
            &Uuid::new_v4().to_string(),
            0,
            [0; 32],
        )?);
    }
    let other = Uuid::new_v4().to_string();
    check(&other)?;
    drop(first);
    let _reused = Permit::reserve(&sheprd, &other, 0, [0; 32])?;
    Ok(())
}

#[cfg(unix)]
#[test]
fn inherited_descriptors_do_not_extend_a_probe() -> anyhow::Result<()> {
    let root = tempfile::tempdir()?;
    let store = host(root.path(), "simple");
    let id = Uuid::new_v4().to_string();
    let lease = Permit::reserve(&store, &id, 0, [0; 32])?;
    // Simulate a concurrent fork before exec closes inherited descriptors.
    let _instance = lease._instance.0.try_clone()?;
    let _global = lease._global.0.try_clone()?;
    drop(lease);
    assert!(try_lock(&root.path().join("probe-slots/0.lock"))?.is_some());
    let _next = Permit::reserve(&store, &id, 0, [0; 32])?;
    Ok(())
}

#[test]
fn expired_limit_doubles_once_per_batch_and_resets_on_success() -> anyhow::Result<()> {
    let root = tempfile::tempdir()?;
    let store = host(root.path(), "simple");
    let id = Uuid::new_v4().to_string();
    let mut lease = Permit::reserve(&store, &id, 0, [0; 32])?;
    let path = lease.path.clone();
    lease.record(ProbeStatus::Limited)?;
    lease.record(ProbeStatus::Limited)?;
    drop(lease);
    for expected in [1000, 2000] {
        let mut backoff: Backoff = serde_json::from_reader(File::open(&path)?)?;
        assert_eq!(backoff.delay_ms, expected);
        backoff.until_ms = 1;
        fs::write(&path, serde_json::to_vec(&backoff)?)?;
        let mut lease = Permit::reserve(&store, &id, 0, [0; 32])?;
        lease.record(if expected == 1000 {
            ProbeStatus::Limited
        } else {
            ProbeStatus::Supported
        })?;
    }
    assert!(!path.exists());
    Ok(())
}
