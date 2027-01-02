//! A command grant permits one run against a disposable workspace snapshot.
//! The host file tools retain responsibility for reviewed, persistent edits.

use std::{io, path::Path};

use serde_json::Value;

#[cfg(all(
    target_os = "linux",
    any(target_arch = "x86_64", target_arch = "aarch64")
))]
mod linux;

#[cfg(all(
    target_os = "linux",
    any(target_arch = "x86_64", target_arch = "aarch64")
))]
use linux as platform;

#[cfg(not(all(
    target_os = "linux",
    any(target_arch = "x86_64", target_arch = "aarch64")
)))]
mod platform {
    use super::*;

    pub(super) const DESCRIPTION: &str = "Shell unavailable on this platform";

    pub(super) async fn run(_: &Path, _: &str) -> io::Result<Value> {
        Err(io::Error::new(io::ErrorKind::Unsupported, DESCRIPTION))
    }
}

pub(super) fn description() -> &'static str {
    platform::DESCRIPTION
}

pub(super) async fn execute(cwd: &Path, command: &str) -> io::Result<Value> {
    platform::run(cwd, command).await
}
