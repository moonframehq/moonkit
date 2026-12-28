use crate::{Point, Rect, Size, clean};

const MAX_COMMENT: usize = 2000;
const MAX_SELECTOR: usize = 4000;
/// Elements a region lists.
const MAX_COVERED: usize = 8;
const MAX_SUMMARY: usize = 300;
const MAX_DATA: usize = 8 * 1024;

/// What a note is about.
///
/// All but [`Anchor::Page`] come from [`Report::parse`](crate::picker::Report::parse)
/// alone, so a page's own words in them are always cleaned and bounded. A text
/// that was cut ends with an ellipsis.
#[derive(Clone, Debug, PartialEq)]
pub enum Anchor {
    Element(ElementAnchor),
    Selection(SelectionAnchor),
    Region(RegionAnchor),
    /// The page as a whole.
    Page,
    Sent(SentAnchor),
}

/// An element the person picked.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ElementAnchor {
    selector: String,
    tag: String,
    text: String,
    html: String,
}

impl ElementAnchor {
    pub(crate) fn new(selector: String, tag: &str, text: &str, html: &str) -> Option<Self> {
        Some(Self {
            selector: exact(selector)?,
            tag: clean::word(tag),
            text: clean::line(text, 300),
            html: clean::line(html, 2000),
        })
    }

    #[must_use]
    pub fn selector(&self) -> &str {
        &self.selector
    }

    #[must_use]
    pub fn tag(&self) -> &str {
        &self.tag
    }

    #[must_use]
    pub fn text(&self) -> &str {
        &self.text
    }

    /// On one line.
    #[must_use]
    pub fn html(&self) -> &str {
        &self.html
    }
}

/// Text the person selected.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SelectionAnchor {
    selector: String,
    tag: String,
    quote: String,
}

impl SelectionAnchor {
    pub(crate) fn new(selector: String, tag: &str, quote: &str) -> Option<Self> {
        Some(Self {
            selector: exact(selector)?,
            tag: clean::word(tag),
            quote: clean::line(quote, 1000),
        })
    }

    /// The closest element around all of it.
    #[must_use]
    pub fn selector(&self) -> &str {
        &self.selector
    }

    #[must_use]
    pub fn tag(&self) -> &str {
        &self.tag
    }

    #[must_use]
    pub fn quote(&self) -> &str {
        &self.quote
    }
}

/// A rectangle drawn over the page.
#[derive(Clone, Debug, PartialEq)]
pub struct RegionAnchor {
    rect: Rect,
    viewport: Size,
    container: String,
    covers: Vec<Covered>,
    text: String,
}

impl RegionAnchor {
    /// `drawn` is in the viewport, which was scrolled to `scroll`. What could
    /// not be read of `covers` is left out.
    pub(crate) fn new(
        drawn: Rect,
        scroll: Point,
        viewport: Size,
        container: String,
        covers: impl IntoIterator<Item = Option<Covered>>,
        text: &str,
    ) -> Option<Self> {
        Some(Self {
            rect: drawn.offset(scroll),
            viewport,
            container: exact(container)?,
            covers: covers.into_iter().take(MAX_COVERED).flatten().collect(),
            text: clean::line(text, 600),
        })
    }

    /// On the page, not in the viewport.
    #[must_use]
    pub fn rect(&self) -> Rect {
        self.rect
    }

    /// The viewport it was drawn in.
    #[must_use]
    pub fn viewport(&self) -> Size {
        self.viewport
    }

    /// The selector of the closest element around all it covers.
    #[must_use]
    pub fn container(&self) -> &str {
        &self.container
    }

    #[must_use]
    pub fn covers(&self) -> &[Covered] {
        &self.covers
    }

    #[must_use]
    pub fn text(&self) -> &str {
        &self.text
    }
}

/// An element a region covers.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Covered {
    selector: String,
    tag: String,
    text: String,
}

impl Covered {
    pub(crate) fn new(selector: String, tag: &str, text: &str) -> Option<Self> {
        Some(Self {
            selector: exact(selector)?,
            tag: clean::word(tag),
            text: clean::line(text, 120),
        })
    }

    #[must_use]
    pub fn selector(&self) -> &str {
        &self.selector
    }

    #[must_use]
    pub fn tag(&self) -> &str {
        &self.tag
    }

    #[must_use]
    pub fn text(&self) -> &str {
        &self.text
    }
}

/// A result the page sent, such as the variant picked in a mockup.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SentAnchor {
    summary: String,
    data: String,
}

impl SentAnchor {
    /// Too much data is refused rather than cut into JSON that does not parse.
    pub(crate) fn new(summary: &str, data: &serde_json::Value) -> Option<Self> {
        let summary = clean::line(summary, MAX_SUMMARY);
        let data = if data.is_null() {
            String::new()
        } else {
            data.to_string()
        };
        if data.len() > MAX_DATA || (summary.is_empty() && data.is_empty()) {
            return None;
        }
        Some(Self {
            summary,
            data: clean::raw(&data),
        })
    }

    #[must_use]
    pub fn summary(&self) -> &str {
        &self.summary
    }

    /// JSON on one line, or empty.
    #[must_use]
    pub fn data(&self) -> &str {
        &self.data
    }
}

/// A selector as it came, as a cleaned one could name another element. The
/// picker escapes what [`clean::line`] would change, so any other is not its own.
fn exact(selector: String) -> Option<String> {
    (clean::line(&selector, MAX_SELECTOR) == selector).then_some(selector)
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
        if comment.is_empty() && !matches!(anchor, Anchor::Sent(_)) {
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
