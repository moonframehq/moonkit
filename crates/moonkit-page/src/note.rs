use crate::{Rect, Size, clean};

const MAX_COMMENT: usize = 2000;

/// What a note is about. A page's own words in it are cleaned and bounded.
#[derive(Clone, Debug, PartialEq)]
pub enum Anchor {
    Element {
        selector: String,
        tag: String,
        text: String,
        html: String,
    },
    Selection {
        selector: String,
        tag: String,
        quote: String,
    },
    /// A rectangle drawn over the page.
    Region {
        /// On the page, not in the viewport.
        rect: Rect,
        /// The viewport it was drawn in.
        viewport: Size,
        /// The selector of the closest element around all it covers.
        container: String,
        covers: Vec<Covered>,
        text: String,
    },
    /// The page as a whole.
    Page,
    /// A result the page sent, such as the variant picked in a mockup.
    Sent {
        summary: String,
        /// JSON on one line, or empty.
        data: String,
    },
}

/// An element a region covers.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Covered {
    pub selector: String,
    pub tag: String,
    pub text: String,
}

/// What a person says about a part of a page.
#[derive(Clone, Debug, PartialEq)]
pub struct Note {
    anchor: Anchor,
    comment: String,
}

impl Note {
    /// `None` when it would say nothing. Only a result the page sent can go
    /// without a comment.
    #[must_use]
    pub fn new(anchor: Anchor, comment: &str) -> Option<Self> {
        let comment = clean::line(comment, MAX_COMMENT);
        if comment.is_empty() && !matches!(anchor, Anchor::Sent { .. }) {
            return None;
        }
        Some(Self { anchor, comment })
    }

    #[must_use]
    pub fn anchor(&self) -> &Anchor {
        &self.anchor
    }

    /// One line, empty only for a result the page sent.
    #[must_use]
    pub fn comment(&self) -> &str {
        &self.comment
    }
}
