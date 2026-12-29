/// A speech processing result.
pub type Result<T, E = Error> = std::result::Result<T, E>;

/// Why PCM conversion or WAV decoding failed.
#[derive(Debug, thiserror::Error, PartialEq, Eq)]
#[non_exhaustive]
pub enum Error {
    /// The input does not start with a RIFF/WAVE header.
    #[error("missing RIFF/WAVE header")]
    MissingHeader,
    /// The format chunk is too short to describe PCM.
    #[error("incomplete WAV format chunk")]
    ShortFormat,
    /// Playback metadata exceeds 64 KiB.
    #[error("WAV stream header too large")]
    HeaderTooLarge,
    /// Sample rate outside 8–192 kHz.
    #[error("unsupported sample rate {0} Hz")]
    UnsupportedRate(u32),
    /// Unsupported encoding, channel count or sample width.
    #[error("unsupported WAV format {format} ({channels} channels, {bits} bits)")]
    UnsupportedFormat {
        /// WAVE format tag.
        format: u16,
        /// Interleaved channels.
        channels: u16,
        /// Bits per sample.
        bits: u16,
    },
    /// Samples precede their format.
    #[error("WAV data before format")]
    DataBeforeFormat,
    /// No sample chunk follows the header.
    #[error("missing WAV data chunk")]
    MissingData,
}
