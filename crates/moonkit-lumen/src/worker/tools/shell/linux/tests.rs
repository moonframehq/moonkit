use std::{
    fs,
    os::unix::{fs::symlink, net::UnixListener},
};

use super::*;

#[tokio::test]
async fn rejects_invalid_requests_and_system_roots() -> io::Result<()> {
    for bad in ["", " ", "a\0b", &"b".repeat(32 * 1024 + 1)] {
        assert!(
            matches!(run(Path::new("/"), bad).await, Err(err) if err.kind() == io::ErrorKind::InvalidInput)
        );
    }
    for root in ["/", "/tmp", "/proc", "/usr/bin"] {
        assert!(
            matches!(snapshot::prepare(Path::new(root)).await, Err(err) if err.kind() == io::ErrorKind::PermissionDenied)
        );
    }
    Ok(())
}

#[tokio::test]
async fn excludes_links_special_files_secrets_and_hidden_directories() -> io::Result<()> {
    let temp = tempfile::tempdir()?;
    let root = temp.path().join("project");
    let source = root.join("src");
    fs::create_dir_all(&source)?;
    let outside = temp.path().join("outside");
    fs::write(&outside, "synthetic")?;
    symlink(&outside, source.join("link"))?;
    symlink(temp.path(), source.join("parent"))?;
    fs::hard_link(&outside, source.join("alias"))?;
    let _socket = UnixListener::bind(source.join("agent.sock"))?;
    rustix::fs::mkfifoat(rustix::fs::CWD, source.join("pipe"), rustix::fs::Mode::RUSR)?;
    for name in [
        "credentials.json",
        "id_rsa",
        "private.key",
        ".env",
        "cert.PEM",
    ] {
        fs::write(source.join(name), "synthetic")?;
    }
    fs::create_dir(root.join(".git"))?;
    fs::write(source.join("file"), "contents")?;
    let snapshot = snapshot::prepare(&root).await?;
    assert!(!snapshot.path().join(".git").exists());
    let copy = snapshot.path().join("src");
    assert_eq!(fs::read_to_string(copy.join("file"))?, "contents");
    assert_eq!(fs::read_dir(copy)?.count(), 1);
    let alias = temp.path().join("alias");
    symlink(&root, &alias)?;
    assert!(snapshot::prepare(&alias).await.is_err());
    Ok(())
}

#[tokio::test]
async fn refuses_oversized_snapshots_before_copying() -> io::Result<()> {
    let temp = tempfile::tempdir()?;
    fs::File::create_new(temp.path().join("large"))?.set_len(256 * 1024 * 1024)?;
    assert!(
        matches!(snapshot::prepare(temp.path()).await, Err(err) if err.kind() == io::ErrorKind::FileTooLarge)
    );
    Ok(())
}

#[tokio::test]
#[ignore = "requires a Linux kernel permitting Bubblewrap user namespaces"]
async fn shell_output_and_exit_status() -> io::Result<()> {
    let temp = tempfile::tempdir()?;
    let output = run(temp.path(), "printf out; printf err >&2; exit 7").await?;
    assert_eq!(output["exitCode"], 7);
    assert_eq!(output["stdout"], "out");
    assert_eq!(output["stderr"], "err");
    Ok(())
}

#[tokio::test]
#[ignore = "requires Linux Bubblewrap and Python 3"]
async fn disposable_filesystem_private_env_and_network_denial() -> io::Result<()> {
    let temp = tempfile::tempdir()?;
    let root = temp.path().join("project");
    fs::create_dir(&root)?;
    fs::write(root.join("note"), "original")?;
    fs::write(temp.path().join("outside"), "synthetic")?;
    let output = run(&root, r#"set -e
[ "$PWD" = /workspace ]
[ "$HOME" = /tmp/home ]
[ "$(cat note)" = original ]
[ ! -e ../outside ]
[ ! -e /etc/passwd ]
[ ! -e /proc/self ]
[ ! -e /run ]
[ ! -e /home ]
[ ! -w /usr/bin ]
[ ! -w /input/note ]
echo changed > note
touch created
python3 -IS - <<'PYTHON'
import errno, os, socket
assert not set(os.environ) - {'HOME', 'TMPDIR', 'PATH', 'LANG', 'PWD', 'LC_CTYPE', 'SHLVL', '_', 'OLDPWD'}
for family in (socket.AF_INET, socket.AF_INET6, socket.AF_UNIX):
    try:
        s = socket.socket(family)
    except OSError as error:
        assert error.errno == errno.ENOSYS
    else:
        raise AssertionError('socket creation succeeded')
print('isolated')
PYTHON"#).await?;
    assert_eq!(output["exitCode"], 0, "{output}");
    assert_eq!(output["stdout"], "isolated\n");
    assert_eq!(fs::read_to_string(root.join("note"))?, "original");
    assert!(!root.join("created").exists());
    Ok(())
}

#[tokio::test]
#[ignore = "requires a Linux kernel permitting Bubblewrap user namespaces"]
async fn cancelling_monitor_closes_detached_descendant_pipe() -> io::Result<()> {
    let temp = tempfile::tempdir()?;
    let mut child = launch(
        temp.path(),
        "setsid sh -c 'echo detached; exec sleep 60' & wait",
    )?;
    let mut stdout = child.stdout.take().ok_or_else(unavailable)?;
    let mut started = [0; b"ready\ndetached\n".len()];
    tokio::time::timeout(Duration::from_secs(5), stdout.read_exact(&mut started)).await??;
    assert_eq!(&started, b"ready\ndetached\n");
    drop(child);
    // The detached process inherits stdout. EOF proves the namespace died
    // with the monitor even though this descendant changed process groups.
    let mut tail = Vec::new();
    tokio::time::timeout(Duration::from_secs(3), stdout.read_to_end(&mut tail)).await??;
    assert!(tail.is_empty());
    Ok(())
}

#[tokio::test]
#[ignore = "requires a Linux kernel permitting Bubblewrap user namespaces"]
async fn overflow_stops_tree_while_other_stream_is_idle() -> io::Result<()> {
    let temp = tempfile::tempdir()?;
    for (command, stream) in [
        ("yes output & sleep 60", "stdout"),
        ("yes error >&2 & sleep 60", "stderr"),
    ] {
        let output =
            tokio::time::timeout(Duration::from_secs(5), run(temp.path(), command)).await??;
        assert_eq!(output["truncated"], true);
        assert_eq!(output[stream].as_str().map(str::len), Some(LIMIT));
    }
    Ok(())
}

#[tokio::test]
async fn missing_input_cannot_run_command_without_sandbox() -> io::Result<()> {
    let temp = tempfile::tempdir()?;
    let child = launch(&temp.path().join("missing"), "printf success");
    let result = match child {
        Ok(child) => capture(child).await,
        Err(err) => Err(err),
    };
    assert!(result.is_err());
    Ok(())
}
