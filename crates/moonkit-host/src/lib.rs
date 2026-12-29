//! Discover programs on the host where they will run, including a service or
//! a noninteractive SSH session with a short PATH. No features are required.
//!
//! Choose a [policy](Policy) explicitly. [Expand](Environment::search) once,
//! then reuse the same directories for detection and for a child's PATH.
//! Use [exact](Environment::exact) for a filtered or already expanded PATH.
//! No shell is started and lookup never consults the environment again.
//!
//! ```
//! use moonkit_host::{Environment, Policy};
//!
//! let search = Environment::current().search(Policy::Moonframe);
//! if let Some(tool) = search.first(["~/bin/tool", "tool"]) {
//!     let mut command = std::process::Command::new(tool);
//!     command.env("PATH", search.join()?);
//! }
//! # Ok::<(), moonkit_host::Error>(())
//! ```
//!
//! [Environment::current] uses Moonframe's environment-only home rule.
//! For Sheprd ACP and client installation, supply `home: std::env::home_dir()`
//! and for Moltis supply `home: moltis_config::home_dir()` using struct update
//! syntax with `..Environment::current()`. Keep login shell probing, agent
//! recipes and decisions about which programs count as installed in the app.
//!
//! Discovery checks local files, follows symlinks and preserves path spelling.
//! Relative and empty PATH entries depend on the working directory. Only use
//! trusted inputs and handle launch failure separately.

mod environment;
mod error;
mod lookup;
mod search;

pub use crate::{
    environment::Environment,
    error::{Error, Result},
    lookup::is_executable,
    search::{Policy, SearchPath},
};
