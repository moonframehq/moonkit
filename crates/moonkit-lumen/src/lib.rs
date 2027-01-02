//! Lumen ACP agent. The default build exposes only the provider control protocol.
//! Enable `worker` in the helper executable and `local` for on-device inference.
//! The application installs its platform hooks once per helper process and
//! supplies the Tokio runtime. Keep provider control on a private pipe.
//! `worker` also brings `durable`, the model of a run that outlives its
//! worker. `store-tests` adds the suite every durable store must pass.
pub mod protocol;

#[cfg(feature = "worker")]
mod context;
#[cfg(feature = "worker")]
pub mod durable;
#[cfg(feature = "worker")]
mod error;
#[cfg(feature = "worker")]
mod harness;
#[cfg(all(unix, feature = "local"))]
mod local_models;
#[cfg(feature = "worker")]
mod platform;
#[cfg(feature = "worker")]
mod private_file;
#[cfg(feature = "worker")]
mod project;
#[cfg(feature = "worker")]
mod providers;
#[cfg(feature = "worker")]
mod rpc;
#[cfg(feature = "worker")]
mod worker;

#[cfg(all(unix, feature = "local"))]
pub use local_models::run as run_local;
#[cfg(feature = "worker")]
pub use {
    error::{Error, Result},
    platform::{Platform, install},
    providers::run as run_providers,
    worker::{Shutdown, inventory, run},
};
