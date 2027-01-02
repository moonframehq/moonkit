//! Shared pull request observations, refresh claims and GitHub rate limits.
//!
//! Memory storage and the blocking [`Store`] contract are always available.
//! The default `json` and `sqlite` features add atomic JSON files and bundled
//! SQLite. Turn off default features to link a different SQLite binding.
//! The `async` feature adds the async storage contract and its memory adapter.
//! Apps own credentials, authorized fleet membership, transport and timers.
//!
//! ```
//! use moonkit_github::{Account, MemoryStore, Refresh, Resource, Scope, Store, UnixMillis};
//!
//! let store = MemoryStore::default();
//! let account = Account::new("github.com", "user:42")?;
//! let key = Scope::new(account, "work", "org/project")?.pull(12)?;
//! let now = UnixMillis::from_secs(100);
//! let decision = store.transaction(|cache| {
//!     cache.begin(&key, Resource::GraphQl, &[], UnixMillis::from_secs(10), now)
//! })?;
//! if let Refresh::Fetch(lease) = decision {
//!     // Fetch outside the transaction, then finish or release on failure.
//!     store.transaction(|cache| { cache.release(&lease); Ok(()) })?;
//! }
//! # Ok::<(), moonkit_github::Error>(())
//! ```
mod budget;
mod cache;
mod error;
mod fleet;
#[cfg(feature = "json")]
mod json;
mod model;
mod store;

#[cfg(feature = "sqlite")]
pub use cache::sqlite::SqliteStore;
#[cfg(feature = "json")]
pub use json::JsonStore;
pub use {
    crate::{
        budget::{Budget, Limit, Quota, Resource},
        cache::{Cache, Lease, Refresh},
        error::{Error, Result},
        fleet::{ForwardedRequest, Request, Route},
        model::{
            Account, Check, Checks, Field, Key, Outcome, Report, Review, Sample, Scope, Snapshot,
            State, Summary,
        },
        store::{MemoryStore, Store},
    },
    moonkit_time::UnixMillis,
};
#[cfg(feature = "async")]
pub use {async_trait::async_trait, store::AsyncStore};
