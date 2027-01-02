//! Child processes that stop at a chosen point and are killed there. Each is
//! this test binary again, running one test that does nothing by itself.
use std::{
    env,
    io::{BufRead, BufReader, Read, Write, stdin, stdout},
    process::{Command, Stdio},
};

const REACHED: &str = "reached ";

/// In the child: say where it is and stay there.
pub(super) fn wait_for_the_kill(at: &str) -> ! {
    // Not println, which the test harness captures.
    let mut out = stdout().lock();
    writeln!(out, "\n{REACHED}{at}").unwrap();
    out.flush().unwrap();
    let _ = stdin().read(&mut [0]);
    panic!("the parent did not kill this process");
}

/// Run `test` in a child and kill it where it stops. Returns where that was,
/// or `None` if it finished.
pub(super) fn run(test: &str, variables: &[(&str, &str)]) -> Option<String> {
    let mut child = Command::new(env::current_exe().unwrap())
        .args(["--exact", test, "--nocapture"])
        .envs(variables.iter().copied())
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let reached = BufReader::new(child.stdout.take().unwrap())
        .lines()
        .map(Result::unwrap)
        .find_map(|line| line.strip_prefix(REACHED).map(str::to_owned));
    if reached.is_some() {
        child.kill().unwrap();
    }
    let status = child.wait().unwrap();
    assert_eq!(status.success(), reached.is_none());
    reached
}
