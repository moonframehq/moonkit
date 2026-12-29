//! Mono WAV recordings and interleaved 16-bit PCM playback streams.

use crate::{Error, Result, vad::check_rate};

/// The size of the header [`Wav::to_bytes`] writes.
pub const HEADER: usize = 44;

/// 16-bit mono PCM audio at a rate.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Wav {
    /// Samples per second.
    pub rate: u32,
    /// Mono samples in playback order.
    pub samples: Vec<i16>,
}

impl Wav {
    /// Wrap signed mono PCM without conversion.
    #[must_use]
    pub fn new(rate: u32, samples: Vec<i16>) -> Self {
        Self { rate, samples }
    }

    /// Samples from -1 to 1, clamped.
    #[must_use]
    pub fn from_f32(rate: u32, samples: &[f32]) -> Self {
        Self::new(
            rate,
            samples
                .iter()
                .map(|sample| (sample.clamp(-1.0, 1.0) * f32::from(i16::MAX)) as i16)
                .collect(),
        )
    }

    /// Little-endian samples, without a header.
    #[must_use]
    pub fn pcm(&self) -> Vec<u8> {
        self.samples
            .iter()
            .flat_map(|sample| sample.to_le_bytes())
            .collect()
    }

    /// A RIFF/WAVE file: PCM, mono, 16 bits.
    #[must_use]
    pub fn to_bytes(&self) -> Vec<u8> {
        let len = self.samples.len() * 2;
        let mut data = header_sized(self.rate, 1, u32::try_from(len).unwrap_or(u32::MAX));
        data.reserve(len);
        data.extend(self.samples.iter().flat_map(|sample| sample.to_le_bytes()));
        data
    }

    /// Reads 16-bit mono PCM at 8–192 kHz, skipping chunks other than `fmt `
    /// and `data`. A `data` size larger than the file (as a stream's header
    /// writes) reads to its end.
    pub fn parse(bytes: &[u8]) -> Result<Self> {
        let info = scan(bytes, Layout::Recording)?.ok_or(Error::MissingData)?;
        let pcm = &bytes[info.offset..];
        let samples = decode(&pcm[..pcm.len().min(info.data_bytes as usize)]).collect();
        Ok(Self::new(info.rate, samples))
    }

    /// Split near quiet moments in the final third of each piece. The
    /// requested upper bound is raised to at least three seconds.
    #[must_use]
    pub fn pieces(self, seconds: u32) -> Vec<Self> {
        let rate = self.rate.max(1) as usize;
        let most = rate.saturating_mul(seconds.max(3) as usize);
        if self.samples.len() <= most {
            return vec![self];
        }
        // A quiet moment, and how closely one is looked for.
        let (moment, step) = ((rate / 4).max(1), (rate / 20).max(1));
        let mut left = self.samples.as_slice();
        let mut pieces = Vec::new();
        while left.len() > most {
            // No last piece too short to hear anything in.
            let end = most.min(left.len() - rate);
            let loud = |at: &usize| -> u64 {
                let heard = left[*at..].iter().take(moment);
                heard.map(|sample| u64::from(sample.unsigned_abs())).sum()
            };
            let quiet = (most * 2 / 3..end - moment).step_by(step).min_by_key(loud);
            let (piece, rest) = left.split_at(quiet.map_or(end, |at| at + moment / 2));
            pieces.push(Self::new(self.rate, piece.to_vec()));
            left = rest;
        }
        pieces.push(Self::new(self.rate, left.to_vec()));
        pieces
    }

    /// Duration in seconds, treating a missing rate as 1 Hz.
    #[must_use]
    pub fn seconds(&self) -> f64 {
        self.samples.len() as f64 / f64::from(self.rate.max(1))
    }

    /// Whether it holds anything above silence. A microphone the system
    /// refused delivers exact zeros.
    #[must_use]
    pub fn has_audio(&self) -> bool {
        self.samples.iter().any(|sample| sample.unsigned_abs() > 32)
    }
}

/// The 44-byte header of 16-bit PCM at `rate` with `channels`, sized for a
/// stream: its lengths are as large as they go, for audio still arriving.
#[must_use]
pub fn header(rate: u32, channels: u16) -> Vec<u8> {
    header_sized(rate, channels, u32::MAX - 36)
}

fn header_sized(rate: u32, channels: u16, data: u32) -> Vec<u8> {
    let frame = channels.saturating_mul(2);
    let mut out = Vec::with_capacity(HEADER);
    out.extend_from_slice(b"RIFF");
    out.extend_from_slice(&data.saturating_add(36).to_le_bytes());
    out.extend_from_slice(b"WAVEfmt ");
    out.extend_from_slice(&16u32.to_le_bytes());
    out.extend_from_slice(&1u16.to_le_bytes());
    out.extend_from_slice(&channels.to_le_bytes());
    out.extend_from_slice(&rate.to_le_bytes());
    out.extend_from_slice(&rate.saturating_mul(u32::from(frame)).to_le_bytes());
    out.extend_from_slice(&frame.to_le_bytes());
    out.extend_from_slice(&16u16.to_le_bytes());
    out.extend_from_slice(b"data");
    out.extend_from_slice(&data.to_le_bytes());
    out
}

/// Whether `bytes` start as a WAV file does.
#[must_use]
pub fn is_wav(bytes: &[u8]) -> bool {
    bytes.len() >= 12 && &bytes[..4] == b"RIFF" && &bytes[8..12] == b"WAVE"
}

/// The layout of a 16-bit PCM stream, available before the first sample.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct StreamHeader {
    /// Number of samples per interleaved frame.
    pub channels: u16,
    /// Frames per second.
    pub rate: u32,
    /// Offset of the first sample from the start of the RIFF header.
    pub offset: usize,
    /// Declared byte count. A live stream may end sooner.
    pub data_bytes: u32,
}

/// Inspect a growing RIFF/WAVE prefix. Returns `Ok(None)` until the data
/// chunk header arrives. Playback accepts 1–8 channels, 8–192 kHz and up
/// to 64 KiB of metadata. The caller retains and extends the prefix.
pub fn stream_header(bytes: &[u8]) -> Result<Option<StreamHeader>> {
    scan(bytes, Layout::Playback)
}

/// Decode complete little-endian PCM16 samples in interleaved order.
/// Keep a trailing odd byte for the next block.
#[must_use]
pub fn floats(bytes: &[u8]) -> Vec<f32> {
    decode(bytes)
        .map(|sample| f32::from(sample) / 32768.0)
        .collect()
}

fn decode(bytes: &[u8]) -> impl Iterator<Item = i16> + '_ {
    bytes
        .as_chunks::<2>()
        .0
        .iter()
        .copied()
        .map(i16::from_le_bytes)
}

#[derive(Clone, Copy)]
enum Layout {
    Recording,
    Playback,
}

fn scan(bytes: &[u8], layout: Layout) -> Result<Option<StreamHeader>> {
    if bytes.len() < 12 && matches!(layout, Layout::Playback) {
        return Ok(None);
    }
    if !is_wav(bytes) {
        return Err(Error::MissingHeader);
    }
    let mut at = 12;
    let mut audio = None;
    while bytes.len().saturating_sub(at) >= 8 {
        let id = &bytes[at..at + 4];
        let data_bytes = u32_at(bytes, at + 4);
        let body = at + 8;
        if id == b"data" {
            let (channels, rate) = audio.ok_or(Error::DataBeforeFormat)?;
            return Ok(Some(StreamHeader {
                channels,
                rate,
                offset: body,
                data_bytes,
            }));
        }
        let size = data_bytes as usize;
        let end = body.saturating_add(size);
        // RIFF chunks include a pad byte outside the declared size.
        at = end.saturating_add(size & 1);
        if matches!(layout, Layout::Playback) && at - 12 > 65536 {
            return Err(Error::HeaderTooLarge);
        }
        if id != b"fmt " {
            continue;
        }
        if size < 16 {
            return Err(Error::ShortFormat);
        }
        let Some(fmt) = bytes.get(body..end) else {
            return match layout {
                Layout::Playback => Ok(None),
                Layout::Recording => Err(Error::ShortFormat),
            };
        };
        let format = u16_at(fmt, 0);
        let channels = u16_at(fmt, 2);
        let rate = u32_at(fmt, 4);
        check_rate(rate)?;
        let bits = u16_at(fmt, 14);
        let supported = match layout {
            Layout::Recording => format == 1 && channels == 1,
            Layout::Playback => {
                (1..=8).contains(&channels)
                    && (format == 1 || (format == 0xfffe && extensible_pcm(fmt)))
            },
        };
        if bits != 16 || !supported {
            return Err(Error::UnsupportedFormat {
                format,
                channels,
                bits,
            });
        }
        audio = Some((channels, rate));
    }
    Ok(None)
}

fn extensible_pcm(fmt: &[u8]) -> bool {
    // WAVEFORMATEXTENSIBLE identifies the encoding by its SubFormat GUID.
    const PCM: [u8; 16] = [
        1, 0, 0, 0, 0, 0, 0x10, 0, 0x80, 0, 0, 0xaa, 0, 0x38, 0x9b, 0x71,
    ];
    fmt.len() >= 40 && u16_at(fmt, 16) >= 22 && fmt[24..40] == PCM
}

fn u16_at(bytes: &[u8], at: usize) -> u16 {
    u16::from_le_bytes([bytes[at], bytes[at + 1]])
}

fn u32_at(bytes: &[u8], at: usize) -> u32 {
    u32::from_le_bytes([bytes[at], bytes[at + 1], bytes[at + 2], bytes[at + 3]])
}
