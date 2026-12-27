//! What coding agents, their sub-agents and you say to each other, read out of
//! the logs Claude Code and Codex keep.
//!
//! Everything here is a pure function of the lines it is given: no file, no
//! thread, no clock and no UI. An app finds and watches the logs, gives each
//! its own [`Reader`], and pushes the [`Event`]s it answers into one [`Talk`].
//! It may hide secrets in an event first, with [`Event::redact`], or push events
//! of its own for what no log says.
//!
//! [`Talk::transcript`] is then who there is and what was said, in order;
//! [`Transcript::moment`] who works and who waits at a time, and [`Replay`]
//! turns playing time into that time, with quiet hours folded.
//!
//! The logs are private formats of other programs. A line that is not
//! understood is passed over and counted ([`Reader::unread`]), never an error.
//!
//! Every text is as the log has it, and may be from a web page, a file or
//! another computer. Treat it as such: it may hold control characters, which a
//! terminal obeys, and what looks like markup. Who is said to speak is for
//! showing, and no proof of who did.
//!
//! # Example
//!
//! ```
//! use moonkit_agent_talk::{App, Kind, Reader, Talk};
//!
//! let line = br#"{"type":"user","uuid":"u1","sessionId":"s1",
//!     "timestamp":"2026-12-26T10:20:00.000Z",
//!     "message":{"role":"user","content":"Why is search slow?"}}"#;
//!
//! let mut reader = Reader::new(App::Claude);
//! let mut talk = Talk::default();
//! talk.extend(reader.line(line));
//!
//! let transcript = talk.transcript();
//! assert_eq!(transcript.messages[0].kind, Kind::Prompt);
//! ```

mod agent;
mod claude;
mod codex;
mod command;
mod message;
mod moment;
mod pairs;
mod reader;
mod replay;
mod talk;
mod words;

pub use {
    agent::{Agent, AgentId, App},
    message::{
        Access, Address, Approval, Event, Excerpt, Group, Kind, Message, MessageId, Party, Shared,
        Words,
    },
    moment::{Moment, Wait},
    moonkit_time::UnixMillis,
    reader::Reader,
    replay::{Pace, Replay},
    talk::{Talk, Transcript},
};
