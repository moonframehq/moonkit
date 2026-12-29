//! Speech processing without devices, transport or a runtime. All APIs are
//! available with no Cargo features.
//!
//! Use [`speakable`] on a complete reply or [`SpeechChunks`] on successive
//! snapshots. To capture speech, feed mono samples to [`vad::Resampler`],
//! pass complete 20 ms frames to [`vad::Vad`] and encode each utterance
//! with [`Wav::from_f32`]. Keep incomplete frames for the next input block.
//!
//! ```
//! use moonkit_voice::SpeechChunks;
//!
//! let mut chunks = SpeechChunks::default().with_link_words("the link in the chat");
//! assert_eq!(chunks.next("**Done**. Open"), ["Done."]);
//! assert_eq!(chunks.finish("**Done**. Open https://example.org"), ["Open the link in the chat"]);
//! ```

mod chunks;
mod error;
mod text;
pub mod vad;
pub mod wav;

pub use {
    chunks::{GATHER, LONGEST, SpeechChunks},
    error::{Error, Result},
    text::{LINK_WORDS, remove_code_fences, remove_tables, speakable, speakable_with},
    wav::Wav,
};
