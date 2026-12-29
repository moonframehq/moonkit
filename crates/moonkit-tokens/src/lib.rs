//! What coding agents' model replies used, what that would cost at API
//! prices, and a span of it folded into what a usage page shows.
//!
//! Everything here is a pure function of what it is given: no clock, files,
//! database or UI. An app keeps a record of each reply where it likes, asks a
//! [`Span`] which times to read, and hands what it read to [`Summary::fold`]
//! as [`Row`]s. It may add replies up by session, model, speed and
//! [`Span::bucket_of`] first, in SQL for example: the summary is the same.
//!
//! Costs are estimates. A plan does not bill this way, and a model without a
//! known price is left out of every cost and counted in [`Totals::unpriced`].
//!
//! # Example
//!
//! ```
//! use moonkit_tokens::{Range, Row, Span, Summary, Tokens, Totals, UnixMillis};
//!
//! let now = UnixMillis(1_794_916_800_000);
//! let span = Span::ending(Range::Week, now, 0);
//! let rows = [Row {
//!     at: now,
//!     session: "s1".into(),
//!     agent: "claude".into(),
//!     model: "claude-opus-5-5".into(),
//!     tokens: Tokens { input: 1_000_000, ..Tokens::default() },
//!     ..Row::default()
//! }];
//! let summary = Summary::fold(&span, &rows, Totals::default(), Vec::new());
//! assert_eq!(summary.series.len(), 7);
//! assert_eq!(summary.totals.cost.total(), 4.0);
//! ```

mod error;
mod price;
mod project;
mod span;
mod summary;
mod tokens;

pub use {
    error::{Error, Result},
    moonkit_time::UnixMillis,
    price::{Cost, Price, families, family, price},
    project::project,
    span::{Bucket, Range, Span},
    summary::{
        AgentPoint, MAX_SHARES, Machine, Point, Row, Share, Summary, TOP_SESSIONS, TopSession,
        Totals,
    },
    tokens::{Speed, Tokens},
};
