# Voice extraction checks

The extraction compared the local Moonframe tree at `36bfab632` and Sheprd
at `2c12a8e985`. A separate local harness compiled the original pure Rust
functions alongside Moonkit. The app sources and harness are not needed
to run `cargo test --locked -p moonkit-voice`.

| Reference | Inputs | Matching results |
| --- | --- | --- |
| Both resamplers | 32 input/output rate pairs, 50 variable-length blocks each | Every output sample |
| Both detectors | 128 streams of 500 frames each, changing amplitude every 13 frames | Every frame's event, returned samples and manual stop |
| Moonframe voice-core | 512 mixed Markdown replies, 30 successive snapshots each | Cleaned replies, intermediate chunks and final flushes |
| Moonframe WAV | 32 encoded recordings and their prefixes of lengths 0 through 63 | Encoded bytes, parse success or failure and decoded audio |
| Sheprd WAV | 1,280 PCM headers varying channel count, rate and metadata length, plus every signed 16-bit value | Acceptance, layout, sample offset, declared length and normalized samples |

## Adoption

- WAV decoding and both resampler rates now use the playback range of
  8,000 through 192,000 Hz. Handle `Resampler::new(from, to)?` and
  `Error::UnsupportedRate` before feeding samples. This bounds the
  conversion ratio even for malformed recordings.
- Streaming now keeps URLs and fence markers intact across forced cuts,
  derives open fences from the current snapshot and skips numbered list
  markers. These cases deliberately differ from the original chunker.
- Moonframe uses `Vad::default()`. Sheprd uses `Vad::immediate()` and
  `with_link_words("the link in the chat")`. Pass a full 320-sample frame
  and its RMS level. For custom pauses short enough to end speech during
  warm-up, Moonkit returns the completed audio. A manual stop also
  includes any later speech buffered during the same warm-up.
- Sheprd should keep the RIFF prefix for `wav::stream_header` and buffer
  partial frames in the app. Moonkit checks the PCM subtype of extensible
  headers. Its live header uses Moonframe's data length of `u32::MAX - 36`,
  while Sheprd writes `u32::MAX`. Neither is a finished recording length.
- The text comparisons used Moonframe. Sheprd should check its action
  button grammar and regex behavior before replacing its own parser.
  Moltis still needs a comparison of provider options and WAV overflow
  handling before adoption.
