#![allow(clippy::panic, clippy::unwrap_used)]

use moonkit_voice::vad::{
    FRAME, MAX_FRAMES, PREROLL_FRAMES, RATE as CAPTURE_RATE, Resampler, TAIL_FRAMES, Vad, VadStep,
    WARMUP_FRAMES, loudness, rms,
};

const SECOND: usize = CAPTURE_RATE as usize;

fn tone(amplitude: f32, hertz: f32, rate: usize, samples: usize) -> Vec<f32> {
    (0..samples)
        .map(|index| amplitude * (std::f32::consts::TAU * hertz * index as f32 / rate as f32).sin())
        .collect()
}

/// Runs 16 kHz samples through the detector as the listener does.
fn steps(vad: &mut Vad, samples: &[f32]) -> Vec<VadStep> {
    samples
        .as_chunks::<FRAME>()
        .0
        .iter()
        .filter_map(|frame| vad.frame(frame, rms(frame)))
        .collect()
}

#[test]
fn resampling_keeps_length_and_level() {
    for from in [48_000, 44_100, 16_000, 8_000] {
        let mut out = Vec::new();
        Resampler::new(from, CAPTURE_RATE)
            .unwrap()
            .push(&vec![0.5; from as usize], &mut out);
        let expected = f64::from(CAPTURE_RATE);
        assert!(
            (out.len() as f64 - expected).abs() <= 1.0,
            "{from}: {}",
            out.len()
        );
        assert!(out[10..].iter().all(|sample| (sample - 0.5).abs() < 1e-4));
    }
}

#[test]
fn resampling_in_blocks_matches_one_pass() {
    let input = tone(0.5, 440.0, 48_000, 4_800);
    let mut whole = Vec::new();
    Resampler::new(48_000, CAPTURE_RATE)
        .unwrap()
        .push(&input, &mut whole);
    let mut blocks = Vec::new();
    let mut resampler = Resampler::new(48_000, CAPTURE_RATE).unwrap();
    for block in input.chunks(437) {
        resampler.push(block, &mut blocks);
    }
    assert_eq!(whole, blocks);
}

#[test]
fn resampling_keeps_speech_and_softens_what_cannot_be_kept() {
    let mut speech = Vec::new();
    Resampler::new(48_000, CAPTURE_RATE)
        .unwrap()
        .push(&tone(0.5, 440.0, 48_000, 48_000), &mut speech);
    let peak = speech
        .iter()
        .fold(0f32, |most, sample| most.max(sample.abs()));
    assert!(peak > 0.45, "{peak}");
    // 15 kHz cannot exist at 16 kHz; averaging keeps most of it out.
    let mut high = Vec::new();
    Resampler::new(48_000, CAPTURE_RATE)
        .unwrap()
        .push(&tone(0.5, 15_000.0, 48_000, 48_000), &mut high);
    assert!(rms(&high[100..]) < 0.2, "{}", rms(&high[100..]));
}

#[test]
fn levels_are_on_a_sixty_decibel_scale() {
    assert_eq!(loudness(0.0), 0.0);
    assert_eq!(loudness(1.0), 1.0);
    assert!(loudness(0.001).abs() < 1e-4);
    assert!((loudness(0.0316) - 0.5).abs() < 0.01);
    assert_eq!(rms(&[]), 0.0);
    assert!((rms(&[0.5, -0.5]) - 0.5).abs() < 1e-6);
}

#[test]
fn a_pause_after_speech_ends_the_utterance_with_its_preroll() {
    let mut vad = Vad::default();
    let mut audio = tone(0.001, 100.0, SECOND, SECOND);
    audio.extend(tone(0.2, 300.0, SECOND, SECOND));
    audio.extend(tone(0.001, 100.0, SECOND, SECOND * 2));
    let steps = steps(&mut vad, &audio);
    assert_eq!(steps.len(), 2);
    assert_eq!(steps[0], VadStep::Speaking);
    let VadStep::Ended(samples) = &steps[1] else {
        panic!("no utterance: {steps:?}");
    };
    // 300 ms before, the second of speech, and 300 ms after it.
    assert_eq!(samples.len(), (PREROLL_FRAMES + 50 + TAIL_FRAMES) * FRAME);
    assert!(rms(&samples[..PREROLL_FRAMES * FRAME]) < 0.01);
    assert!(!vad.speaking());
    assert!(vad.floor().is_some_and(|floor| floor < 0.01));
}

#[test]
fn a_shorter_pause_does_not_end_it() {
    let mut vad = Vad::default();
    let mut audio = tone(0.001, 100.0, SECOND, SECOND);
    audio.extend(tone(0.2, 300.0, SECOND, SECOND));
    audio.extend(tone(0.001, 100.0, SECOND, SECOND));
    audio.extend(tone(0.2, 300.0, SECOND, SECOND / 2));
    assert_eq!(steps(&mut vad, &audio), [VadStep::Speaking]);
    assert!(vad.speaking());
    let samples = vad.end_now().unwrap_or_default();
    assert!(samples.len() > SECOND * 2);
    assert_eq!(vad.end_now(), None);
}

#[test]
fn a_click_is_not_speech() {
    let mut vad = Vad::default();
    let mut audio = tone(0.001, 100.0, SECOND, SECOND);
    audio.extend(tone(0.5, 300.0, SECOND, SECOND / 10));
    audio.extend(tone(0.001, 100.0, SECOND, SECOND * 2));
    assert!(steps(&mut vad, &audio).is_empty());
    assert_eq!(vad.end_now(), None);
}

#[test]
fn sending_now_takes_even_a_short_word() {
    let mut vad = Vad::default();
    let mut audio = tone(0.001, 100.0, SECOND, SECOND);
    audio.extend(tone(0.2, 300.0, SECOND, SECOND / 10));
    assert!(steps(&mut vad, &audio).is_empty());
    assert!(vad.end_now().is_some_and(|samples| !samples.is_empty()));
}

#[test]
fn an_utterance_stops_at_two_minutes() {
    let mut vad = Vad::default();
    // Words of 400 ms with 200 ms between them, after a quiet second.
    let mut audio = tone(0.001, 100.0, SECOND, SECOND);
    for _ in 0..250 {
        audio.extend(tone(0.2, 300.0, SECOND, SECOND * 2 / 5));
        audio.extend(tone(0.001, 100.0, SECOND, SECOND / 5));
    }
    let steps = steps(&mut vad, &audio);
    assert_eq!(steps.first(), Some(&VadStep::Speaking));
    let Some(VadStep::Ended(samples)) = steps.get(1) else {
        panic!("no utterance: {}", steps.len());
    };
    assert!(samples.len() <= MAX_FRAMES * FRAME);
    assert!(samples.len() >= (MAX_FRAMES - 30) * FRAME);
}

#[test]
fn a_steady_hum_stops_counting_as_speech() {
    let mut vad = Vad::default();
    let mut audio = tone(0.001, 100.0, SECOND, SECOND);
    audio.extend(tone(0.02, 120.0, SECOND, SECOND * 30));
    let steps = steps(&mut vad, &audio);
    assert!(steps.len() <= 2, "{}", steps.len());
    assert!(matches!(steps.last(), None | Some(VadStep::Ended(_))));
}

/// Words of 300 ms with 100 ms between them, as speech has gaps.
fn words(count: usize) -> Vec<f32> {
    let mut audio = Vec::new();
    for _ in 0..count {
        audio.extend(tone(0.2, 300.0, SECOND, SECOND * 3 / 10));
        audio.extend(tone(0.001, 100.0, SECOND, SECOND / 10));
    }
    audio
}

#[test]
fn speech_under_way_when_listening_starts_is_heard() {
    let mut vad = Vad::default();
    // No quiet lead-in: the first frame is already speech.
    let mut audio = words(4);
    audio.extend(tone(0.001, 100.0, SECOND, SECOND * 2));
    let steps = steps(&mut vad, &audio);
    assert_eq!(steps.first(), Some(&VadStep::Speaking), "{steps:?}");
    let Some(VadStep::Ended(samples)) = steps.get(1) else {
        panic!("no utterance: {steps:?}");
    };
    // From the very start: the warm-up frames are heard once settled.
    assert!(samples.len() >= SECOND * 3 / 2, "{}", samples.len());
}

#[test]
fn a_steady_room_at_the_start_is_never_speech_and_speech_over_it_is() {
    for amplitude in [0.005, 0.02, 0.05, 0.1] {
        let mut vad = Vad::default();
        let room = tone(amplitude, 120.0, SECOND, SECOND * 3);
        assert!(steps(&mut vad, &room).is_empty(), "{amplitude}");
        assert_eq!(vad.end_now(), None);
        let mut audio = tone(amplitude * 10.0, 300.0, SECOND, SECOND);
        audio.extend(tone(amplitude, 120.0, SECOND, SECOND * 2));
        let steps = steps(&mut vad, &audio);
        assert_eq!(
            steps.first(),
            Some(&VadStep::Speaking),
            "{amplitude}: {steps:?}"
        );
        assert!(
            matches!(steps.get(1), Some(VadStep::Ended(_))),
            "{amplitude}"
        );
    }
}

#[test]
fn sending_now_during_the_warm_up_keeps_what_was_said() {
    let mut vad = Vad::default();
    let audio = words(1);
    assert!(steps(&mut vad, &audio[..FRAME * (WARMUP_FRAMES - 5)]).is_empty());
    assert!(vad.end_now().is_some_and(|samples| !samples.is_empty()));
}

#[test]
fn a_short_pause_during_replay_returns_the_completed_audio_once() {
    let mut input = vec![0.25; FRAME * 15];
    input.resize(FRAME * WARMUP_FRAMES, 0.0);
    let mut vad = Vad::with_pause(3);
    assert_eq!(steps(&mut vad, &input), [VadStep::Ended(
        input[..FRAME * 18].to_vec()
    )]);
    assert_eq!(vad.end_now(), None);

    let mut vad = Vad::with_pause(3);
    assert!(steps(&mut vad, &input[..FRAME * 19]).is_empty());
    assert_eq!(vad.end_now().as_deref(), Some(&input[..FRAME * 18]));
    assert_eq!(vad.end_now(), None);
}

#[test]
fn first_frame_calibration_reports_the_exact_start_and_stop_frames() {
    let mut vad = Vad::immediate();
    let quiet = [0.0; FRAME];
    let speech = [0.1; FRAME];
    assert_eq!(vad.frame(&quiet, 0.0), None);
    assert!(vad.floor().is_some());
    for _ in 0..14 {
        assert_eq!(vad.frame(&speech, rms(&speech)), None);
    }
    assert_eq!(vad.frame(&speech, rms(&speech)), Some(VadStep::Speaking));
    for _ in 0..64 {
        assert_eq!(vad.frame(&quiet, 0.0), None);
    }
    let mut expected = quiet.to_vec();
    expected.extend(speech.repeat(15));
    expected.extend(quiet.repeat(15));
    assert_eq!(vad.frame(&quiet, 0.0), Some(VadStep::Ended(expected)));
}

#[test]
fn irregular_device_blocks_yield_identical_wav_utterances() {
    use moonkit_voice::Wav;
    let mut input = vec![0.0; 44100];
    input.extend(tone(0.35, 310., 44100, 44100));
    input.extend(vec![0.0; 88200]);
    let record = |block| {
        let mut vad = Vad::default();
        let mut resampler = Resampler::new(44100, CAPTURE_RATE).unwrap();
        let mut pending = Vec::new();
        let mut files = Vec::new();
        for part in input.chunks(block) {
            resampler.push(part, &mut pending);
            for event in steps(&mut vad, &pending) {
                if let VadStep::Ended(samples) = event {
                    files.push(Wav::from_f32(CAPTURE_RATE, &samples).to_bytes());
                }
            }
            pending.drain(..pending.len() / FRAME * FRAME);
        }
        files
    };
    let files = record(443);
    assert_eq!(files, record(input.len()));
    assert_eq!(files.len(), 1);
    let wav = Wav::parse(&files[0]).unwrap_or_else(|e| panic!("{e}"));
    assert_eq!(wav.rate, CAPTURE_RATE);
    assert!(wav.has_audio());
    assert_eq!(wav.samples.len(), 80 * FRAME);
}

#[test]
fn a_manual_stop_drains_both_sides_of_a_warmup_pause() {
    let mut vad = Vad::with_pause(3);
    let mut input = vec![0.25; FRAME * 15];
    input.resize(FRAME * 18, 0.0);
    input.resize(FRAME * 24, 0.5);
    assert!(steps(&mut vad, &input).is_empty());
    let audio = vad.end_now().unwrap_or_default();
    assert_eq!(audio.len(), input.len());
    assert_eq!(audio, input);
    assert_eq!(vad.end_now(), None);
}

#[test]
fn resampling_checks_both_rates_before_processing_any_samples() {
    use moonkit_voice::Error;
    for rate in [0, 1, 7999, 192001, u32::MAX] {
        assert_eq!(
            Resampler::new(rate, CAPTURE_RATE).unwrap_err(),
            Error::UnsupportedRate(rate)
        );
        assert_eq!(
            Resampler::new(CAPTURE_RATE, rate).unwrap_err(),
            Error::UnsupportedRate(rate)
        );
    }
    for (from, to) in [(8_000, 192_000), (192_000, 8_000)] {
        let mut samples = Vec::new();
        Resampler::new(from, to)
            .unwrap()
            .push(&[0.5; 25], &mut samples);
        assert!(!samples.is_empty());
        assert!(samples.len() <= 25 * 24);
    }
}
