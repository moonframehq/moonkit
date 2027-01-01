//! Bubblewrap is the only execution path. Its PID namespace init dies with
//! the monitor, so cancellation also kills orphans and detached sessions.

mod filter;
mod snapshot;
#[cfg(test)]
mod tests;

use std::{io, path::Path, process::Stdio, time::Duration};

use {
    serde_json::{Value, json},
    tokio::{
        io::AsyncReadExt,
        process::{Child, Command},
    },
};

pub(super) const DESCRIPTION: &str = "Run offline in a disposable Linux workspace copy (hidden files and links excluded, changes discarded)";
const TIMEOUT: Duration = Duration::from_secs(30);
const LIMIT: usize = 48 * 1024;
const READY: &[u8] = b"ready\n";
const BWRAP: &str = "/usr/bin/bwrap";

pub(super) async fn run(cwd: &Path, command: &str) -> io::Result<Value> {
    if command.trim().is_empty() || command.len() > 32 * 1024 || command.contains('\0') {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "Invalid shell command",
        ));
    }
    tokio::time::timeout(TIMEOUT, async {
        let snapshot = snapshot::prepare(cwd).await?;
        let child = launch(snapshot.path(), command)?;
        capture(child).await
    })
    .await
    .map_err(|_| io::Error::new(io::ErrorKind::TimedOut, "Sandbox time limit exceeded"))?
}

fn unavailable() -> io::Error {
    io::Error::new(
        io::ErrorKind::Unsupported,
        "Cannot start the isolated shell. Linux requires Bubblewrap with user namespaces and seccomp.",
    )
}

fn launch(snapshot: &Path, command: &str) -> io::Result<Child> {
    let mut process = Command::from(crate::platform::command(BWRAP));
    process
        .current_dir("/")
        .env_clear()
        .kill_on_drop(true)
        .stdin(Stdio::from(filter::program()?))
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .args([
            "--die-with-parent",
            "--new-session",
            "--unshare-user",
            "--disable-userns",
            "--unshare-pid",
            "--unshare-ipc",
            "--unshare-net",
            "--unshare-uts",
            "--hostname",
            "workspace",
            "--cap-drop",
            "ALL",
            "--clearenv",
            "--setenv",
            "PATH",
            "/usr/bin:/bin",
            "--setenv",
            "HOME",
            "/tmp/home",
            "--setenv",
            "LANG",
            "C",
            "--setenv",
            "TMPDIR",
            "/tmp",
            "--ro-bind",
            "/usr/bin",
            "/usr/bin",
            "--ro-bind",
            "/usr/lib",
            "/usr/lib",
            "--ro-bind",
            "/bin",
            "/bin",
            "--ro-bind",
            "/lib",
            "/lib",
            "--ro-bind-try",
            "/lib64",
            "/lib64",
            "--ro-bind-try",
            "/usr/lib64",
            "/usr/lib64",
            "--dev-bind",
            "/dev/null",
            "/dev/null",
            "--size",
            "67108864",
            "--tmpfs",
            "/tmp",
            "--dir",
            "/tmp/home",
            "--size",
            "268435456",
            "--tmpfs",
            "/workspace",
            "--ro-bind",
        ])
        .arg(snapshot)
        .args([
            "/input",
            "--remount-ro",
            "/",
            "--chdir",
            "/workspace",
            "--seccomp",
            "0",
            "--",
            // Apply hard limits inside the new user namespace. Limit setup
            // and descendants alike. No host procfs, sysfs, or runtime dirs.
            "/usr/bin/prlimit",
            "--core=0:0",
            "--nofile=128:128",
            "--nproc=48:48",
            "--as=1073741824:1073741824",
            "--cpu=25:25",
            "--fsize=67108864:67108864",
            "--",
            "/bin/sh",
            "-ec",
            // No command interpolation in the trusted setup script. Only a
            // successful setup can report a normal command exit status.
            r#"exec </dev/null
umask 077
/bin/cp -R /input/. /workspace/
printf 'ready\n'
exec /bin/sh -c "$1""#,
            "sandbox",
            command,
        ]);
    seal_descriptors(&mut process);
    process.spawn().map_err(|err| {
        if matches!(
            err.kind(),
            io::ErrorKind::NotFound | io::ErrorKind::PermissionDenied
        ) {
            unavailable()
        } else {
            err
        }
    })
}

// No safe Command option marks foreign, non-CLOEXEC descriptors on Linux.
// Do it only in the forked child, preserving stdio and Rust's exec error pipe
// until execve. A kernel without close_range must fail before executing.
#[allow(unsafe_code)]
fn seal_descriptors(process: &mut Command) {
    // SAFETY: the child performs a single raw syscall on scalar arguments
    // and returns errno on failure. No allocation, locking or parent changes.
    unsafe {
        process.pre_exec(|| {
            if libc::syscall(
                libc::SYS_close_range,
                3u32,
                u32::MAX,
                libc::CLOSE_RANGE_CLOEXEC,
            ) != 0
            {
                return Err(io::Error::last_os_error());
            }
            Ok(())
        });
    }
}

async fn capture(mut child: Child) -> io::Result<Value> {
    let mut stdout = child.stdout.take().ok_or_else(unavailable)?;
    let mut stderr = child.stderr.take().ok_or_else(unavailable)?;
    let mut marker = [0; READY.len()];
    if stdout.read_exact(&mut marker).await.is_err() || marker != READY {
        return Err(unavailable());
    }
    let (mut out, mut err) = (Vec::new(), Vec::new());
    let (mut out_chunk, mut err_chunk) = ([0u8; 4096], [0u8; 4096]);
    let (mut out_open, mut err_open) = (true, true);
    // Stop the whole tree at the first overflow, even if it ignores
    // SIGPIPE or leaves the other stream open without writing to it.
    while (out_open || err_open) && out.len() <= LIMIT && err.len() <= LIMIT {
        tokio::select! {
            result = stdout.read(&mut out_chunk), if out_open => {
                let n = result?;
                out_open = n != 0;
                out.extend_from_slice(&out_chunk[..n]);
            }
            result = stderr.read(&mut err_chunk), if err_open => {
                let n = result?;
                err_open = n != 0;
                err.extend_from_slice(&err_chunk[..n]);
            }
        }
    }
    let truncated = out.len() > LIMIT || err.len() > LIMIT;
    if truncated {
        child.start_kill()?;
    }
    let status = child.wait().await?;
    out.truncate(LIMIT);
    err.truncate(LIMIT);
    Ok(
        json!({"exitCode":status.code(),"stdout":String::from_utf8_lossy(&out),
        "stderr":String::from_utf8_lossy(&err),"truncated":truncated}),
    )
}
