//! A web page that a person and an agent share, whatever engine draws it.
//!
//! The crate holds the scripts that run in the page and the types that read
//! what they answer. It opens no page itself: the app has one, in a web view or
//! in a browser it drives.
//!
//! - [`Reader`] reads the page as text and numbered elements, for an agent.
//! - [`Action`] clicks, fills and presses keys in one of those elements.
//! - [`picker`] lets a person point at a part of the page, and [`prompt`]
//!   writes their [`Note`]s down for an agent.
//!
//! Each of the first two is a [`Call`]: a script, and how to read its answer.
//! An app that implements [`Page`] sends one with [`PageExt::call`]. An app
//! with its own way to run a script, such as an async browser driver, takes
//! [`Call::script`] and gives the answer to [`Call::read`].
//!
//! # What the page can do
//!
//! Everything a page answers or posts is untrusted. It is checked, bounded and
//! stripped of control characters here, but its words are still the page's:
//! show them to an agent as data, never as instructions.
//!
//! Passwords, card numbers and codes are left out where a field can be told to
//! hold one ([`Value::Secret`]). A picture shows what the page does.
//!
//! Run the scripts in a world of their own where the engine has one
//! ([`Scripts::Isolated`]). In the page's own world, the page can change what
//! they see and answer.
//!
//! # Limits
//!
//! Only the main frame is read, and open shadow roots in it: not what is in an
//! `iframe`. [`Action`] uses DOM events, which a page can tell from a person's
//! ([`Action::Locate`] says where to click, for an app that can send real ones).
//!
//! # Example
//!
//! ```
//! use moonkit_page::{Action, Reader};
//!
//! let mut reader = Reader::default();
//! let call = reader.read();
//! // Run `call.script()` in the page, which answers with a string.
//! let answer = r#"{"now":1767225600000,"title":"Crumb","url":"http://localhost:3000/","text":"Hello",
//!     "elements":[{"number":1,"role":"button","name":"Sign up","in_view":true,
//!                  "rect":{"x":1,"y":2,"width":90,"height":30}}],
//!     "omitted":0,"viewport":{"width":800,"height":600},
//!     "scroll":{"x":0,"y":0},"size":{"width":800,"height":1200}}"#;
//! let snapshot = call.read(answer)?;
//! let button = &snapshot.elements[0];
//! assert_eq!(button.to_string(), r#"[s1e1] button "Sign up""#);
//!
//! let click = Action::Click.on(&reader, button.id);
//! assert!(click.script().contains("click"));
//! # Ok::<(), moonkit_page::Error>(())
//! ```

mod act;
mod call;
mod clean;
mod error;
mod geometry;
mod note;
mod page;
pub mod picker;
mod prompt;
mod read;
mod script;
mod watch;

pub use {
    act::{Action, Key, Outcome, Refusal, scroll_by},
    call::Call,
    error::{Error, Result},
    geometry::{Point, Rect, Size},
    note::{Anchor, Covered, ElementAnchor, Note, RegionAnchor, SelectionAnchor, SentAnchor},
    page::{Abilities, Done, Page, PageExt, Scripts},
    prompt::{Noted, prompt},
    read::{Element, ElementId, Reader, Snapshot, Value},
};
