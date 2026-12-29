//! Finding utterances in 16 kHz mono, without a device: a streaming
//! resampler, and a voice activity detector working on 20 ms frames against
//! a noise floor that follows the room.

use {
    crate::{Error, Result},
    std::collections::VecDeque,
};

/// Keep the conversion ratio bounded even for untrusted WAV headers.
pub(crate) fn check_rate(rate: u32) -> Result<()> {
    if !(8_000..=192_000).contains(&rate) {
        return Err(Error::UnsupportedRate(rate));
    }
    Ok(())
}

/// The rate utterances come at.
pub const RATE: u32 = 16_000;
/// Samples in a 20 ms frame.
pub const FRAME: usize = RATE as usize / 50;
/// Frames kept from before speech, so its first syllable is heard.
pub const PREROLL_FRAMES: usize = 15;
/// Frames of speech before an utterance counts: 0.3 s.
pub const MIN_SPEECH_FRAMES: usize = 15;
/// Quiet frames that end an utterance: 1.3 s.
pub const PAUSE_FRAMES: usize = 65;
/// How long a start that never reached speech may stay quiet before it is
/// taken for a click or a cough.
const FALSE_START_FRAMES: usize = 25;
/// Quiet kept after the last speech.
pub const TAIL_FRAMES: usize = 15;
/// The longest utterance: two minutes.
pub const MAX_FRAMES: usize = 120 * 50;
/// How far above the noise floor a frame counts as speech, and the quietest
/// level that ever does.
const OVER_FLOOR: f32 = 3.0;
const MIN_SPEECH_LEVEL: f32 = 0.004;
/// Frames heard before deciding anything: the floor starts at the quietest
/// of them, so listening may start in a noisy room, or mid-sentence, whose
/// gaps between syllables are the room's level. Shorter than
/// [`MIN_SPEECH_FRAMES`] plus a gap, and replayed once the floor is known.
pub const WARMUP_FRAMES: usize = 25;

/// The root mean square of `frame`.
#[must_use]
pub fn rms(frame: &[f32]) -> f32 {
    if frame.is_empty() {
        return 0.0;
    }
    (frame.iter().map(|sample| sample * sample).sum::<f32>() / frame.len() as f32).sqrt()
}

/// An RMS level on a 60 dB scale, for a meter: -60 dBFS and below is 0, full
/// scale is 1.
#[must_use]
pub fn loudness(rms: f32) -> f32 {
    if rms <= 0.0 {
        return 0.0;
    }
    ((20.0 * rms.log10() + 60.0) / 60.0).clamp(0.0, 1.0)
}

/// A streaming linear resampler. Lowering the rate, it first averages over
/// one output period, so what lies above the new limit folds back much less.
#[derive(Debug)]
pub struct Resampler {
    /// Input samples per output sample.
    step: f64,
    /// Where the next output falls, counted in input samples.
    next: f64,
    /// Input samples filtered so far.
    count: f64,
    previous: f32,
    window: VecDeque<f32>,
    taps: usize,
}

impl Resampler {
    /// Convert mono PCM between rates in Hz. Both must be in 8,000..=192,000.
    pub fn new(from: u32, to: u32) -> Result<Self> {
        check_rate(from)?;
        check_rate(to)?;
        let step = f64::from(from) / f64::from(to);
        Ok(Self {
            step,
            next: 0.0,
            count: 0.0,
            previous: 0.0,
            window: VecDeque::new(),
            taps: (step.round() as usize).max(1),
        })
    }

    /// Appends to `output` what `input` gives at the new rate.
    pub fn push(&mut self, input: &[f32], output: &mut Vec<f32>) {
        for &sample in input {
            if self.window.len() == self.taps {
                self.window.pop_front();
            }
            self.window.push_back(sample);
            let filtered = self.window.iter().sum::<f32>() / self.window.len() as f32;
            while self.next <= self.count {
                let between = (self.next - (self.count - 1.0)) as f32;
                output.push(self.previous + (filtered - self.previous) * between);
                self.next += self.step;
            }
            self.previous = filtered;
            self.count += 1.0;
            // Keep both counters small so they stay exact over hours.
            if self.count >= 1_048_576.0 {
                self.count -= 1_048_576.0;
                self.next -= 1_048_576.0;
            }
        }
    }
}

/// What a frame changed.
#[derive(Debug, PartialEq)]
pub enum VadStep {
    /// Speech started: an utterance is under way.
    Speaking,
    /// Samples up to a pause or the two-minute limit.
    Ended(Vec<f32>),
}

/// Finds utterances in a run of 20 ms frames: speech is a frame well above
/// the noise floor, which follows the room while nobody speaks.
#[derive(Debug)]
pub struct Vad {
    /// Quiet frames that end an utterance.
    pause: usize,
    floor: Floor,
    /// The last moments before speech, so its first syllable is kept.
    preroll: VecDeque<f32>,
    utterance: Vec<f32>,
    /// Zero until the first loud frame, then counts toward confirmation.
    voiced: usize,
    quiet: usize,
    /// Where the last speech frame ended in `utterance`.
    voiced_end: usize,
}

#[derive(Debug)]
enum Floor {
    FirstFrame,
    Warming(Vec<([f32; FRAME], f32)>),
    Tracking(f32),
}

impl Default for Vad {
    fn default() -> Self {
        Self::with_pause(PAUSE_FRAMES)
    }
}

impl Vad {
    /// A detector whose utterances end after `pause` quiet frames.
    #[must_use]
    pub fn with_pause(pause: usize) -> Self {
        Self {
            pause: pause.max(1),
            floor: Floor::Warming(Vec::new()),
            preroll: VecDeque::new(),
            utterance: Vec::new(),
            voiced: 0,
            quiet: 0,
            voiced_end: 0,
        }
    }

    /// Use the first frame as the noise floor, as Sheprd does. This avoids
    /// warm-up latency but can miss speech already underway at startup.
    #[must_use]
    pub fn immediate() -> Self {
        Self {
            floor: Floor::FirstFrame,
            ..Self::default()
        }
    }

    /// Hear exactly 20 ms of mono PCM at [`RATE`]. Pass [`rms`] of this
    /// frame as `level` so the same measurement can drive a meter.
    /// By default the first [`WARMUP_FRAMES`] frames are replayed together.
    /// If a short custom pause already ended speech, only the end is returned.
    pub fn frame(&mut self, frame: &[f32; FRAME], level: f32) -> Option<VadStep> {
        match &mut self.floor {
            Floor::Warming(frames) => {
                frames.push((*frame, level));
                if frames.len() < WARMUP_FRAMES {
                    return None;
                }
                self.settle()
            },
            Floor::FirstFrame => self.step(frame, level, level),
            Floor::Tracking(floor) => {
                let floor = *floor;
                self.step(frame, level, floor)
            },
        }
    }

    fn settle(&mut self) -> Option<VadStep> {
        let Floor::Warming(frames) = &mut self.floor else {
            return None;
        };
        if frames.is_empty() {
            return None;
        }
        let quietest = frames
            .iter()
            .map(|(_, level)| *level)
            .fold(f32::INFINITY, f32::min);
        let frames = std::mem::take(frames);
        self.floor = Floor::Tracking(if quietest.is_finite() {
            quietest.max(1e-5)
        } else {
            1e-5
        });
        // Two confirmed utterances cannot fit in 25 frames. Keep the
        // completed audio if both transitions occurred during replay.
        let mut found = None;
        for (frame, level) in frames {
            if let Some(step) = self.frame(&frame, level) {
                found = Some(step);
            }
        }
        found
    }

    fn step(&mut self, frame: &[f32], level: f32, floor: f32) -> Option<VadStep> {
        let loud = level > (floor * OVER_FLOOR).max(MIN_SPEECH_LEVEL);
        // Fall quickly when the room gets quieter and rise slowly with it;
        // during speech rise slower still, so the pauses between words keep
        // the floor down while a new steady hum stops counting in seconds.
        let weight = match (level < floor, loud) {
            (true, _) => 0.1,
            (false, false) => 0.005,
            (false, true) => 0.001,
        };
        self.floor = Floor::Tracking((floor + (level - floor) * weight).max(1e-5));
        if self.voiced == 0 {
            if loud {
                self.utterance.extend(self.preroll.drain(..));
            } else {
                self.preroll.extend(frame);
                let excess = self.preroll.len().saturating_sub(PREROLL_FRAMES * FRAME);
                self.preroll.drain(..excess);
                return None;
            }
        }
        self.utterance.extend_from_slice(frame);
        if loud {
            self.voiced += 1;
            self.quiet = 0;
            self.voiced_end = self.utterance.len();
        } else {
            self.quiet += 1;
        }
        if loud && self.voiced == MIN_SPEECH_FRAMES {
            return Some(VadStep::Speaking);
        }
        if !self.speaking() {
            if self.quiet >= FALSE_START_FRAMES {
                self.reset();
            }
            return None;
        }
        if self.quiet >= self.pause || self.utterance.len() >= MAX_FRAMES * FRAME {
            return self.take_utterance().map(VadStep::Ended);
        }
        None
    }

    /// Drain all pending speech in one take, trimming trailing quiet.
    /// A pause during warm-up can leave another short word after a completed
    /// utterance. Include both in order. The detector keeps its noise floor.
    pub fn end_now(&mut self) -> Option<Vec<f32>> {
        let completed = self.settle();
        let pending = self.take_utterance();
        if let Some(VadStep::Ended(mut samples)) = completed {
            if let Some(tail) = pending {
                samples.extend(tail);
            }
            return Some(samples);
        }
        pending
    }

    fn take_utterance(&mut self) -> Option<Vec<f32>> {
        if self.voiced == 0 {
            return None;
        }
        let mut samples = std::mem::take(&mut self.utterance);
        samples.truncate(self.voiced_end + TAIL_FRAMES * FRAME);
        self.reset();
        Some(samples)
    }

    /// Whether speech is under way.
    #[must_use]
    pub fn speaking(&self) -> bool {
        self.voiced >= MIN_SPEECH_FRAMES
    }

    /// The noise floor now, as an RMS level.
    #[must_use]
    pub fn floor(&self) -> Option<f32> {
        match self.floor {
            Floor::Tracking(level) => Some(level),
            Floor::FirstFrame | Floor::Warming(_) => None,
        }
    }

    fn reset(&mut self) {
        self.utterance.clear();
        self.voiced = 0;
        self.quiet = 0;
        self.voiced_end = 0;
    }
}
