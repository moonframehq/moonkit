//! When jobs run, and where each one stands.
//!
//! Everything here is a pure function of the times it is given: no clock, no
//! thread, no async runtime, no database and no UI. An app sleeps until
//! [`Timing::wake_at`], calls [`Timing::claim`], does the work, and calls
//! [`Timing::finish`].
//!
//! It can keep a [`Timing`] in jobs of its own, or use [`Job`] and implement
//! [`Store`] or [`AsyncStore`], whichever suits its database.
//!
//! ```
//! use moonkit_schedule::{Claim, Missed, Phase, Timing, Trigger, UnixMillis};
//!
//! let trigger = Trigger::every_secs(60)?;
//! let mut timing = Timing::armed(&trigger, UnixMillis(0));
//! assert_eq!(timing.wake_at(), Some(UnixMillis(60_000)));
//!
//! let now = UnixMillis(60_005);
//! let Claim::Run { scheduled_at } = timing.claim(&trigger, Missed::Latest, now) else {
//!     panic!("it is due");
//! };
//! assert_eq!(scheduled_at, UnixMillis(60_000));
//! // The app does the work here.
//! timing.finish(&trigger, Phase::Scheduled, UnixMillis(61_000));
//! assert_eq!(timing.wake_at(), Some(UnixMillis(120_000)));
//! # Ok::<(), moonkit_schedule::Error>(())
//! ```

mod calendar;
mod cron_expr;
mod error;
mod job;
mod store;
mod time;
mod timing;
mod trigger;

pub use {
    async_trait::async_trait,
    calendar::{Day, Days, TimeOfDay},
    cron_expr::CronExpr,
    error::{Error, Result},
    job::{Job, Run},
    store::{AsyncStore, MemoryStore, Store},
    time::{UnixMillis, Zone},
    timing::{Claim, Missed, Phase, Running, State, Timing},
    trigger::Trigger,
};
