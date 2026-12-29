use {
    crate::{Call, ElementId, Point, Reader, Rect, clean, script, watch},
    serde::{Deserialize, Serialize},
    std::{fmt, time::Duration},
};

const SCRIPT: &str = include_str!("act.js");
/// Refuses without looking at the page.
const UNSURE: &str = r#"'{"refused":{"why":"unsure"}}'"#;

/// Something to do to one element of a [`Snapshot`](crate::Snapshot).
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
#[non_exhaustive]
pub enum Action {
    /// Brings it into view and says where it is, for an app that shows a
    /// pointer going there or sends a real click itself. Click at once: the
    /// page can put something else there in the meantime.
    Locate,
    Click,
    /// Replaces what a field holds, or picks a list's option by its value or
    /// its words.
    Fill {
        text: String,
    },
    Press {
        key: Key,
    },
}

/// A key, by its name in the DOM.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[non_exhaustive]
pub enum Key {
    ArrowDown,
    ArrowLeft,
    ArrowRight,
    ArrowUp,
    Enter,
    Escape,
}

impl Action {
    /// How long after [`Action::on`] an action may still be done. A page that is
    /// busy for longer refuses it as [`Refusal::TooLate`], so one an app gave up
    /// on is not done behind its back: wait for an answer a little longer than
    /// this, and don't stop an action by dropping its answer alone.
    ///
    /// It guards against a busy page, not a hostile one: where scripts are
    /// [`Shared`](crate::Scripts::Shared) a page can change the clock this is
    /// told by, as it can call its own click handlers.
    pub const LIMIT: Duration = Duration::from_secs(4);

    /// `reader` is the one that read `element`: with any other it is refused
    /// as [`Refusal::Stale`]. Run the call at once: it is good for
    /// [`Action::LIMIT`].
    ///
    /// An action whose [`Call`] is dropped before it reads an answer, as when
    /// the page did not answer in time, may have been done. Those asked for
    /// after it are refused as [`Refusal::Unsure`] until the page is read again,
    /// so that nothing is bought twice.
    #[must_use]
    pub fn on(&self, reader: &Reader, element: ElementId) -> Call<Outcome> {
        let ElementId { snapshot, number } = element;
        // JSON is a JavaScript expression, so the text arrives as data.
        let action = serde_json::json!(self);
        let token = reader.token(snapshot);
        if reader.watch.unsure(snapshot) {
            return Call::new(UNSURE.to_owned(), |answer| {
                Ok(serde_json::from_str::<Raw>(answer)?.into())
            });
        }
        let until = reader.watch.until(Self::LIMIT, watch::ours());
        let script = format!(
            "{}({}, {snapshot}, \"{token}\", {number}, {action}, {until})",
            SCRIPT.trim(),
            script::dom()
        );
        // Showing where it is changes nothing a second time.
        let acting = (*self != Self::Locate).then(|| reader.watch.acting(snapshot));
        Call::new(script, move |answer| {
            let raw = serde_json::from_str::<Raw>(answer)?;
            if let Some(acting) = acting {
                acting.heard();
            }
            Ok(raw.into())
        })
    }
}

/// Scrolls the page by so many CSS pixels, and answers with where it is then.
#[must_use]
pub fn scroll_by(x: i32, y: i32) -> Call<Point> {
    let script = format!(
        "(function () {{ window.scrollBy({{ left: {x}, top: {y}, behavior: \"instant\" }}); \
         return JSON.stringify({{ x: window.scrollX, y: window.scrollY }}); }})()"
    );
    Call::new(script, |answer| Ok(serde_json::from_str(answer)?))
}

/// What came of an [`Action`].
#[derive(Clone, Debug, PartialEq)]
pub enum Outcome {
    /// It was done, to what shows here in the viewport. Whether the page did
    /// anything with it is seen by reading it again.
    Done(Rect),
    /// The page's content is as it was, though the element may have been
    /// scrolled to or focused.
    Refused(Refusal),
}

#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum Refusal {
    /// The page changed since it was read: read it again.
    Stale,
    Hidden,
    Disabled,
    /// Something else is over it, such as a dialog, or a frame in it would get
    /// the click.
    Covered {
        by: String,
    },
    NotEditable,
    NoSuchOption,
    /// The field holds only what it can read, such as a number or a date, and
    /// this is not that. It keeps what it held.
    InvalidValue,
    /// The page was busy for [`Action::LIMIT`], before the action or in what it
    /// does as one begins. It was not clicked, filled in or sent, though it may
    /// have heard the press of the button or key.
    TooLate,
    /// No answer came to an earlier action, which may have been done: read the
    /// page again. This one was not done.
    Unsure,
}

/// The sentence an agent reads.
impl fmt::Display for Refusal {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Stale => f.write_str("the page changed since you read it: read it again"),
            Self::Hidden => f.write_str("the element is not visible"),
            Self::Disabled => f.write_str("the element is disabled"),
            Self::Covered { by } => write!(f, "something else is over the element: {by:?}"),
            Self::NotEditable => f.write_str("the element takes no text"),
            Self::NoSuchOption => f.write_str("the list has no such option"),
            Self::TooLate => f.write_str("the page was busy for too long, so this was not done"),
            Self::Unsure => f.write_str(
                "this was not done, as an earlier action got no answer and may have been done: \
                 read the page again to see",
            ),
            Self::InvalidValue => f.write_str(
                "the field does not take that value: write a number as 1000.5, a date as \
                 2026-01-31, a time as 09:30 and a color as #1a2b3c, within the field's limits",
            ),
        }
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "snake_case")]
enum Raw {
    Done(Rect),
    Refused(RawRefusal),
}

#[derive(Deserialize)]
struct RawRefusal {
    why: Why,
    #[serde(default)]
    by: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "snake_case")]
enum Why {
    Stale,
    Hidden,
    Disabled,
    Covered,
    NotEditable,
    NoOption,
    InvalidValue,
    TooLate,
    Unsure,
}

impl From<Raw> for Outcome {
    fn from(raw: Raw) -> Self {
        let RawRefusal { why, by } = match raw {
            Raw::Done(rect) => return Self::Done(rect),
            Raw::Refused(refused) => refused,
        };
        Self::Refused(match why {
            Why::Stale => Refusal::Stale,
            Why::Hidden => Refusal::Hidden,
            Why::Disabled => Refusal::Disabled,
            Why::Covered => Refusal::Covered {
                by: clean::line(&by, 100),
            },
            Why::NotEditable => Refusal::NotEditable,
            Why::NoOption => Refusal::NoSuchOption,
            Why::InvalidValue => Refusal::InvalidValue,
            Why::TooLate => Refusal::TooLate,
            Why::Unsure => Refusal::Unsure,
        })
    }
}
