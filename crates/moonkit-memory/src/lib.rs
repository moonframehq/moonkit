//! What apps that remember things share: finding a note again, and which text
//! is safe to keep and show to an agent.
//!
//! It keeps nothing itself. Each app has its own database, schema and rules
//! on who may write, and runs these pure functions around them:
//!
//! - [`Query`] turns what someone typed into SQLite FTS5 expressions, and
//!   [`Keywords`] picks the words of a long prompt worth searching for.
//! - [`Vectors`] finds the nearest embeddings, held in memory, and [`fuse`]
//!   joins several rankings, such as one by word and one by meaning.
//! - [`check`] refuses text that hides something, passes for a prompt or
//!   holds a secret. [`visible`] removes what is hidden instead.
//!
//! There are no features and no model: the app brings the embeddings.
//!
//! # Example
//!
//! ```
//! use moonkit_memory::{Query, check};
//!
//! let note = "Run cargo-nextest, not cargo test";
//! assert_eq!(check(note, &["myapp"]), Ok(()));
//!
//! // Search with each expression until one finds something:
//! // `SELECT ... WHERE notes_fts MATCH ?1 ORDER BY rank`.
//! let query = Query::new("how to nextest?").expect("it has words");
//! let tries: Vec<String> = query.tries().collect();
//! assert_eq!(tries, [
//!     r#""how"* AND "to"* AND "nextest"*"#,
//!     r#""how"* OR "to"* OR "nextest"*"#,
//! ]);
//! ```

mod error;
mod fuse;
mod hidden;
mod keywords;
mod query;
mod safety;
mod secret;
mod vectors;

pub use {
    error::{Error, Result},
    fuse::{RANK_CONSTANT, fuse},
    hidden::visible,
    keywords::Keywords,
    query::Query,
    safety::{Unsafe, check},
    secret::has_secret,
    vectors::Vectors,
};
