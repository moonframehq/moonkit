//! What more than one script is given.

const DOM: &str = include_str!("dom.js");
const FIELDS: &str = include_str!("fields.js");

/// Reads nodes past the names a page gives what is in them.
pub(crate) fn dom() -> &'static str {
    DOM.trim()
}

/// Reads fields, with [`dom`] in it.
pub(crate) fn fields() -> String {
    format!("{}({})", FIELDS.trim(), dom())
}
