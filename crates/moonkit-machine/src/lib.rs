#![doc = include_str!("../README.md")]

mod error;
mod framing;
mod picture;
mod reply;
mod request;

pub use crate::{
    error::{Error, Refusal, Result},
    framing::{MAX_REPLY, PORT, exchange, exchange_with_auth, read_reply},
    picture::{Picture, png_size},
    reply::{AgentCapabilities, Done, Exec, FrameReply, Hello, StreamReply, parse, parse_value},
    request::{
        MACHINE_TYPE_GAP_MS, MACHINE_TYPE_SECONDS, MAX_MACHINE_SCROLL_DELTA,
        MAX_MACHINE_TYPE_CHARS, MachineButton, MachineModifier, Request,
    },
};
