//! Pointing at a part of a page.
//!
//! [`start`] puts the picker over the page, and [`stop`] takes it away. What
//! the person picks arrives as a message through `window.ipc.postMessage`,
//! as wry gives a page, or whatever the app defines under that name. Read each
//! with [`Report::parse`].
//!
//! The picker hides itself for a picture of what was picked: run [`reveal`]
//! once it is taken. It comes back by itself after two seconds.

use {
    crate::{
        Anchor, Covered, Note, Point, Rect, Size,
        clean::{self, line},
    },
    serde::Deserialize,
};

const SCRIPT: &str = include_str!("picker.js");
/// Longer messages are dropped unread.
const MAX_MESSAGE: usize = 64 * 1024;
/// Elements a region lists.
const MAX_COVERED: usize = 8;
const MAX_SELECTOR: usize = 4000;
const MAX_SUMMARY: usize = 300;
const MAX_DATA: usize = 8 * 1024;

/// What a press and a drag do.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Mode {
    /// A click picks an element, and a drag selects text.
    #[default]
    Pick,
    /// A drag draws a region.
    Region,
}

/// Starts picking, or starts again with other notes. `notes` are marked on the
/// page with their number, from one.
#[must_use]
pub fn start<'a>(notes: impl IntoIterator<Item = &'a Note>) -> String {
    let markers: Vec<serde_json::Value> = notes
        .into_iter()
        .enumerate()
        .filter_map(|(index, note)| marker(index + 1, note.anchor()))
        .collect();
    // JSON is a JavaScript expression, so the markers arrive as data.
    format!("{}({})", SCRIPT.trim(), serde_json::Value::from(markers))
}

#[must_use]
pub fn stop() -> &'static str {
    "window.__moonkitPicker && window.__moonkitPicker.disarm()"
}

#[must_use]
pub fn reveal() -> &'static str {
    "window.__moonkitPicker && window.__moonkitPicker.reveal()"
}

#[must_use]
pub fn mode(mode: Mode) -> &'static str {
    match mode {
        Mode::Pick => "window.__moonkitPicker && window.__moonkitPicker.mode(\"pick\")",
        Mode::Region => "window.__moonkitPicker && window.__moonkitPicker.mode(\"region\")",
    }
}

fn marker(number: usize, anchor: &Anchor) -> Option<serde_json::Value> {
    match anchor {
        Anchor::Element { selector, .. } | Anchor::Selection { selector, .. } => (!selector
            .is_empty())
        .then(|| serde_json::json!({ "number": number, "selector": selector })),
        Anchor::Region { rect, .. } => Some(serde_json::json!({
            "number": number,
            "rect": { "x": rect.x(), "y": rect.y(), "width": rect.width(), "height": rect.height() },
        })),
        Anchor::Page | Anchor::Sent { .. } => None,
    }
}

/// What a page posted.
#[derive(Clone, Debug, PartialEq)]
pub enum Report {
    Picked {
        anchor: Anchor,
        /// The part of the viewport to take a picture of, if any shows.
        shot: Option<Rect>,
    },
    /// The person pressed Escape.
    Cancelled,
    /// The page's own script sent a result: `{ kind: "send", summary, data }`.
    /// Take it only from a page the app trusts to, and only as a note the
    /// person still sends.
    Sent(Anchor),
}

impl Report {
    /// `None` for anything malformed or too long: any script in the page can
    /// post what it likes.
    #[must_use]
    pub fn parse(message: &str) -> Option<Self> {
        if message.len() > MAX_MESSAGE {
            return None;
        }
        match serde_json::from_str(message).ok()? {
            Message::Cancel => Some(Self::Cancelled),
            Message::Send { summary, data } => sent(&summary, &data).map(Self::Sent),
            Message::Pick { target } => {
                let (anchor, shot) = target.read()?;
                Some(Self::Picked { anchor, shot })
            },
        }
    }
}

#[derive(Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
enum Message {
    Pick {
        target: Target,
    },
    Cancel,
    Send {
        #[serde(default)]
        summary: String,
        #[serde(default)]
        data: serde_json::Value,
    },
}

#[derive(Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
enum Target {
    Element {
        selector: String,
        tag: String,
        text: String,
        html: String,
        #[serde(default)]
        rect: Option<Rect>,
    },
    Selection {
        selector: String,
        tag: String,
        quote: String,
        #[serde(default)]
        rect: Option<Rect>,
    },
    Region {
        rect: Rect,
        scroll: Point,
        viewport: Size,
        container: String,
        covers: Vec<RawCovered>,
        text: String,
    },
}

#[derive(Deserialize)]
struct RawCovered {
    selector: String,
    tag: String,
    text: String,
}

impl Target {
    fn read(self) -> Option<(Anchor, Option<Rect>)> {
        Some(match self {
            Self::Element {
                selector,
                tag,
                text,
                html,
                rect,
            } => {
                let anchor = Anchor::Element {
                    selector: exact(selector)?,
                    tag: clean::word(&tag),
                    text: line(&text, 300),
                    html: line(&html, 2000),
                };
                (anchor, rect)
            },
            Self::Selection {
                selector,
                tag,
                quote,
                rect,
            } => {
                let anchor = Anchor::Selection {
                    selector: exact(selector)?,
                    tag: clean::word(&tag),
                    quote: line(&quote, 1000),
                };
                (anchor, rect)
            },
            Self::Region {
                rect,
                scroll,
                viewport,
                container,
                covers,
                text,
            } => {
                let covered = |raw: RawCovered| {
                    Some(Covered {
                        selector: exact(raw.selector)?,
                        tag: clean::word(&raw.tag),
                        text: line(&raw.text, 120),
                    })
                };
                let anchor = Anchor::Region {
                    rect: rect.offset(scroll),
                    viewport,
                    container: exact(container)?,
                    covers: covers
                        .into_iter()
                        .take(MAX_COVERED)
                        .filter_map(covered)
                        .collect(),
                    text: line(&text, 600),
                };
                (anchor, Some(rect))
            },
        })
    }
}

/// A selector as it came, as a cleaned one could name another element. The
/// picker escapes what [`line`] would change, so any other is not its own.
fn exact(selector: String) -> Option<String> {
    (line(&selector, MAX_SELECTOR) == selector).then_some(selector)
}

/// Too much data is refused rather than cut into JSON that does not parse.
fn sent(summary: &str, data: &serde_json::Value) -> Option<Anchor> {
    let summary = line(summary, MAX_SUMMARY);
    let data = if data.is_null() {
        String::new()
    } else {
        data.to_string()
    };
    if data.len() > MAX_DATA || (summary.is_empty() && data.is_empty()) {
        return None;
    }
    Some(Anchor::Sent {
        summary,
        data: clean::raw(&data),
    })
}
