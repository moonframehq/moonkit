//! Daytona sandbox operations for blocking and async transports.
//!
//! Each [`Request`] pairs a method, path and optional JSON body with its reply
//! type. Append the path to the configured API root, preserving its prefix.
//! The caller supplies headers, limits response sizes and passes the HTTP
//! status and bytes to [`Request::decode`]. No features or runtime are required.
//!
//! ```
//! use moonkit_daytona::{Named, SandboxId, Readiness, Missing};
//!
//! let create = Named { name: "build", snapshot: None, target: Some("eu") }.request()?;
//! let sandbox = create.decode(201, br#"{"id":"s-1","name":"build","state":"paused"}"#)?;
//! let id = SandboxId::new(&sandbox.id)?;
//! if sandbox.readiness() == Readiness::Stopped {
//!     let start = id.start();
//!     assert_eq!(start.path(), "/sandbox/s-1/start");
//!     start.decode(202, b"")?;
//! }
//! let delete = id.delete(Missing::Status404);
//! delete.decode(404, b"")?;
//! # Ok::<(), moonkit_daytona::Error>(())
//! ```
//!
//! [`Image`] instead requests an unnamed sandbox and reads [`Created`] without
//! requiring a name or inferring readiness. Polling, connecting and deciding
//! whether to delete a sandbox belong to the caller.

mod error;
mod request;
mod response;

pub use crate::{
    error::{Error, Result},
    request::{Image, Method, Missing, Named, Request, SandboxId, list},
    response::{Created, Readiness, Sandbox},
};
