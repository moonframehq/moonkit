//! Whether recent commits may be missing. The one place that decides it: what
//! follows from the answer is up to `Session` and `decide` in `moonkit-lumen`.
use {
    crate::{
        BootId,
        marker::{Found, State},
    },
    moonkit_lumen::durable::{Continuity, ResetGeneration},
};

/// What is in the database file.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum Contents {
    /// No file, or one that lost what its log belongs to.
    Absent,
    /// A file in which no schema was ever committed, so no state either.
    Empty,
    /// The reset generation in the session's record.
    Session(ResetGeneration),
}

/// What the files left behind say about a session.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum Past {
    /// There never was one. At most its creation was interrupted.
    New,
    /// Its marker remains without any records.
    Lost {
        marker: Option<ResetGeneration>,
    },
    Session(Continuity),
}

pub(crate) fn classify(contents: Contents, found: &Found, boot: Option<&BootId>) -> Past {
    let unknown = Past::Session(Continuity::MayHaveLostCommits { marker: None });
    let marker = match (found, contents) {
        (Found::Marker(marker), _) => marker,
        // The marker comes before the first commit, so there was none.
        (Found::Missing, Contents::Absent | Contents::Empty) => return Past::New,
        (Found::Unreadable, Contents::Absent | Contents::Empty) => {
            return Past::Lost { marker: None };
        },
        (Found::Missing | Found::Unreadable, Contents::Session(_)) => return unknown,
    };
    let complete = match (marker.state, &marker.boot, boot) {
        // Synced in full, so a restart lost nothing.
        (State::Clean, ..) => true,
        (State::Open, Some(opened), Some(now)) => opened == now,
        (State::Open, None, _) | (State::Open, _, None) => false,
    };
    let generation = Some(marker.generation);
    match (contents, marker.state) {
        // Nothing was lost, and nothing is there: it was not yet created.
        (Contents::Empty, State::Open) if complete => Past::New,
        // The file comes before the marker, and only a session with records
        // is ever closed.
        (Contents::Absent | Contents::Empty, State::Open | State::Clean) => {
            Past::Lost { marker: generation }
        },
        (Contents::Session(reset), _) if complete && reset == marker.generation => {
            Past::Session(Continuity::Intact)
        },
        (Contents::Session(_), _) => {
            Past::Session(Continuity::MayHaveLostCommits { marker: generation })
        },
    }
}
