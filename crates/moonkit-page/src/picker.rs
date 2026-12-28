//! Pointing at a part of a page.
//!
//! [`start`] puts the picker over the page, and [`stop`] takes it away. What
//! the person picks arrives as a message through `window.ipc.postMessage`,
//! as wry gives a page, or whatever the app defines under that name. It must be
//! in the world the script runs in: with [`Scripts::Isolated`](crate::Scripts::Isolated), the app
//! defines it there. Read each message with [`Report::parse`].
//!
//! Every script here answers with an empty string, as
//! [`Page::evaluate`](crate::Page::evaluate) promises one.
//!
//! The picker hides itself for a picture of what was picked: run [`reveal`]
//! once it is taken. It comes back by itself after two seconds.
//!
//! It answers only to a person's own mouse and keys, not to events the page
//! makes. Where the page can reach `window.ipc`, it can still post a pick
//! nobody made, so show the person what a note is about before it is sent.
//!
//! The HTML of a pick leaves out what hidden fields hold, and what is told to
//! be a secret as [`Value::Secret`](crate::Value::Secret) is.

use {
    crate::{
        Anchor, Covered, ElementAnchor, Note, Point, Rect, RegionAnchor, SelectionAnchor,
        SentAnchor, Size,
    },
    serde::{Deserialize, Serialize},
};

const SCRIPT: &str = include_str!("picker.js");
const FIELDS: &str = include_str!("fields.js");
/// Longer messages are dropped unread.
const MAX_MESSAGE: usize = 64 * 1024;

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
/// page with their number, from one. It always starts in [`Mode::Pick`]: run
/// [`mode`] after it for another, also when starting again.
#[must_use]
pub fn start<'a>(notes: impl IntoIterator<Item = &'a Note>) -> String {
    let markers: Vec<Marker<'_>> = notes
        .into_iter()
        .enumerate()
        .filter_map(|(index, note)| marker(index + 1, note.anchor()))
        .collect();
    // JSON is a JavaScript expression, so the markers arrive as data.
    let markers = serde_json::json!(markers);
    format!("{}({}, {markers})", SCRIPT.trim(), FIELDS.trim())
}

#[must_use]
pub fn stop() -> &'static str {
    "(window.__moonkitPicker && window.__moonkitPicker.disarm(), \"\")"
}

#[must_use]
pub fn reveal() -> &'static str {
    "(window.__moonkitPicker && window.__moonkitPicker.reveal(), \"\")"
}

#[must_use]
pub fn mode(mode: Mode) -> &'static str {
    match mode {
        Mode::Pick => "(window.__moonkitPicker && window.__moonkitPicker.mode(\"pick\"), \"\")",
        Mode::Region => "(window.__moonkitPicker && window.__moonkitPicker.mode(\"region\"), \"\")",
    }
}

/// A note's place, as the picker reads it.
#[derive(Serialize)]
struct Marker<'a> {
    number: usize,
    #[serde(flatten)]
    on: Marked<'a>,
}

#[derive(Serialize)]
#[serde(rename_all = "snake_case")]
enum Marked<'a> {
    Selector(&'a str),
    Rect(Rect),
}

fn marker(number: usize, anchor: &Anchor) -> Option<Marker<'_>> {
    let on = match anchor {
        Anchor::Element(on) => Marked::Selector(on.selector()),
        Anchor::Selection(on) => Marked::Selector(on.selector()),
        Anchor::Region(region) => Marked::Rect(region.rect()),
        Anchor::Page | Anchor::Sent(_) => return None,
    };
    if matches!(on, Marked::Selector("")) {
        return None;
    }
    Some(Marker { number, on })
}

/// What a page posted.
#[derive(Clone, Debug, PartialEq)]
pub enum Report {
    Picked {
        anchor: Anchor,
        /// The part of the viewport to take a picture of, if any shows. The
        /// page says so, and [`Page::capture`](crate::Page::capture) keeps it to what there is.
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
            Message::Send { summary, data } => {
                SentAnchor::new(&summary, &data).map(|sent| Self::Sent(Anchor::Sent(sent)))
            },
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
                let anchor = ElementAnchor::new(selector, &tag, &text, &html)?;
                (Anchor::Element(anchor), rect)
            },
            Self::Selection {
                selector,
                tag,
                quote,
                rect,
            } => {
                let anchor = SelectionAnchor::new(selector, &tag, &quote)?;
                (Anchor::Selection(anchor), rect)
            },
            Self::Region {
                rect,
                scroll,
                viewport,
                container,
                covers,
                text,
            } => {
                let covers = covers
                    .into_iter()
                    .map(|raw| Covered::new(raw.selector, &raw.tag, &raw.text));
                let anchor = RegionAnchor::new(rect, scroll, viewport, container, covers, &text)?;
                (Anchor::Region(anchor), Some(rect))
            },
        })
    }
}
