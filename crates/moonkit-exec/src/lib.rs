//! The `system.exec.v1` payload for paired Moltis nodes and Simple Worker.
//!
//! A host sends a [`SystemExecRequest`] and receives a [`SystemExecReply`].
//! The app owns authentication, framing, request IDs and cancellation. A lost
//! reply leaves the outcome unknown. Repeating a write may run it twice.
//! The VM guest's `argv` and timeout flags belong to a separate protocol.
//!
//! # Simple Worker
//!
//! After authenticating the host and dispatching [`SYSTEM_EXEC_COMMAND`],
//! decode the arguments and validate the entire request before using it.
//!
//! ```
//! use std::time::Duration;
//! use moonkit_exec::{Error, SystemExecRequest};
//!
//! let args = serde_json::json!({
//!     "program": "printf", "args": ["%s", "", "a b"], "timeoutMs": 60000,
//! });
//! let request: SystemExecRequest = serde_json::from_value(args)?;
//! request.validate()?;
//! let timeout = request.effective_timeout(Duration::from_secs(10));
//! assert_eq!(timeout, Duration::from_secs(10));
//! assert_eq!(request.args, ["%s", "", "a b"]);
//! # Ok::<(), Error>(())
//! ```
//!
//! The worker still has to authorize the resolved executable and arguments,
//! resolve the directory inside its execution root, clear inherited variables
//! and pass each argument directly. It owns spawning, draining and bounding
//! both streams, enforcing the timeout and reaping the process tree. Moltis
//! retains the first 32 KiB of each stream and marks truncation in the text.
//!
//! There are no Cargo features. The request and validation rules are adapted
//! from Moltis (see `LICENSE-Moltis`).

mod error;
mod reply;
mod request;

pub use {
    error::{Error, Result},
    reply::SystemExecReply,
    request::{
        SAFE_ENV_ALLOWLIST, SAFE_ENV_PREFIX_ALLOWLIST, SYSTEM_EXEC_COMMAND, SystemExecRequest,
        filter_remote_env, is_safe_remote_env_key, is_valid_env_key,
    },
};
