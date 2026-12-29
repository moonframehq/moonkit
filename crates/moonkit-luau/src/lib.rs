//! The sandboxed Luau state apps run scripts in that they did not write: only
//! the safe standard libraries, a memory limit, a budget of instructions, and
//! globals frozen once the app has added its own.
//!
//! What a script can do beyond computing is what the app adds between [`open`]
//! and [`seal`]. [`Policy`] says what else a script goes without.
//!
//! ```
//! use moonkit_luau::{Limits, Meter, Policy};
//!
//! let meter = Meter::default();
//! let lua = moonkit_luau::open(Limits::default(), Policy::Interactive, &meter)?;
//! // Add the app's globals here, then freeze them.
//! moonkit_luau::seal(&lua)?;
//! // Each run gets the whole budget.
//! meter.reset();
//! moonkit_luau::text(&lua, "assert(string.upper('a') == 'A')", "example").exec()?;
//! # Ok::<(), Box<dyn std::error::Error>>(())
//! ```
//!
//! Load every script with [`text`]. Luau does not verify bytecode, so a file
//! loaded as bytecode could escape the sandbox.
//!
//! The crate has no features. It gives [`mlua`] types, so an app must depend on
//! the same version of it.

mod error;
mod sandbox;

pub use {
    error::{Error, OutOfInstructions, Result},
    sandbox::{Limits, Meter, Policy, open, seal, text},
};
