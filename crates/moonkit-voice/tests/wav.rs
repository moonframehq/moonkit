#![allow(clippy::unwrap_used)]

use moonkit_voice::{
    Error, Wav,
    wav::{HEADER, header, is_wav},
};

#[test]
fn a_wav_round_trips() {
    let wav = Wav::new(16_000, vec![0, 1, -1, i16::MAX, i16::MIN]);
    let bytes = wav.to_bytes();
    assert_eq!(bytes.len(), HEADER + 10);
    assert!(is_wav(&bytes));
    assert_eq!(&bytes[36..40], b"data");
    assert_eq!(
        u32::from_le_bytes([bytes[40], bytes[41], bytes[42], bytes[43]]),
        10
    );
    assert_eq!(Wav::parse(&bytes).unwrap(), wav);
}

#[test]
fn floats_are_clamped_into_sixteen_bits() {
    let wav = Wav::from_f32(8_000, &[0.0, 1.0, -1.0, 2.0, -2.0]);
    assert_eq!(wav.samples, [0, i16::MAX, -i16::MAX, i16::MAX, -i16::MAX]);
    assert!((Wav::new(8_000, vec![0; 4_000]).seconds() - 0.5).abs() < 1e-9);
    assert_eq!(Wav::new(0, vec![0; 4]).seconds(), 4.0);
}

#[test]
fn silence_is_not_audio() {
    assert!(!Wav::new(16_000, vec![0, 5, -32]).has_audio());
    assert!(Wav::new(16_000, vec![0, 400]).has_audio());
}

#[test]
fn parsing_skips_other_chunks_and_reads_a_streamed_header() {
    let mut bytes = b"RIFF\0\0\0\0WAVE".to_vec();
    bytes.extend_from_slice(b"LIST\x03\0\0\0abc\0");
    let fmt = &Wav::new(22_050, vec![]).to_bytes()[12..36];
    bytes.extend_from_slice(fmt);
    bytes.extend_from_slice(b"data\xff\xff\xff\xff");
    bytes.extend_from_slice(&[1, 0, 2, 0, 9]);
    let wav = Wav::parse(&bytes).unwrap();
    assert_eq!(wav.rate, 22_050);
    assert_eq!(wav.samples, [1, 2]);
    let mut streamed = header(24_000, 1);
    streamed.extend_from_slice(&[3, 0]);
    assert_eq!(Wav::parse(&streamed).unwrap().samples, [3]);
}

#[test]
fn what_is_not_mono_sixteen_bit_pcm_is_refused() {
    assert!(matches!(Wav::parse(b"nope"), Err(Error::MissingHeader)));
    let stereo = header(16_000, 2);
    assert!(matches!(
        Wav::parse(&stereo),
        Err(Error::UnsupportedFormat { .. })
    ));
    let no_data = &Wav::new(16_000, vec![]).to_bytes()[..36];
    assert!(matches!(Wav::parse(no_data), Err(Error::MissingData)));
    let mut data_first = b"RIFF\0\0\0\0WAVEdata\x02\0\0\0\x01\0".to_vec();
    data_first.extend_from_slice(&[0; 4]);
    assert!(matches!(
        Wav::parse(&data_first),
        Err(Error::DataBeforeFormat)
    ));
}

#[test]
fn a_stream_header_names_its_rate_and_channels() {
    let bytes = header(48_000, 2);
    assert_eq!(bytes.len(), HEADER);
    assert_eq!(u16::from_le_bytes([bytes[22], bytes[23]]), 2);
    assert_eq!(
        u32::from_le_bytes([bytes[24], bytes[25], bytes[26], bytes[27]]),
        48_000
    );
    assert_eq!(
        u32::from_le_bytes([bytes[28], bytes[29], bytes[30], bytes[31]]),
        192_000
    );
}

#[test]
fn a_long_one_is_cut_where_it_is_quiet() {
    let rate = 1_000;
    let mut samples = vec![900; 25_000];
    // Two pauses, the later one in the last third of the first piece.
    samples[3_000..3_400].fill(1);
    samples[8_000..8_400].fill(1);
    let whole = Wav::new(rate, samples);
    let pieces = whole.clone().pieces(10);
    assert!((8_000..8_400).contains(&pieces[0].samples.len()));
    assert!(pieces.iter().all(|piece| piece.seconds() <= 10.0));
    let joined: Vec<i16> = pieces.into_iter().flat_map(|piece| piece.samples).collect();
    assert_eq!(joined, whole.samples);

    let short = Wav::new(rate, vec![900; 10_000]);
    assert_eq!(short.clone().pieces(10), [short]);
    // What is left over is long enough to hear.
    let over = Wav::new(rate, vec![900; 10_001]).pieces(10);
    assert!(over.len() == 2 && over[1].seconds() >= 1.0);
    assert_eq!(Wav::default().pieces(10).len(), 1);
}

#[test]
fn truncated_headers_and_impossible_sizes_are_rejected_without_allocating_the_claim() {
    let file = header(16_000, 1);
    for end in 0..HEADER {
        assert!(Wav::parse(&file[..end]).is_err());
    }
    let mut invalid = file.clone();
    invalid[16..20].copy_from_slice(&15u32.to_le_bytes());
    assert_eq!(Wav::parse(&invalid), Err(Error::ShortFormat));
    let mut huge = file;
    huge.splice(36..36, *b"JUNK\xff\xff\xff\xff");
    assert_eq!(Wav::parse(&huge), Err(Error::MissingData));
    assert_eq!(Wav::new(u32::MAX, vec![1]).pieces(u32::MAX).len(), 1);
}

#[test]
fn playback_can_start_before_the_first_sample_arrives() {
    use moonkit_voice::wav::{floats, stream_header};
    let mut bytes = header(24_000, 2);
    bytes.splice(36..36, *b"LIST\x03\0\0\0abc\0");
    for end in 0..bytes.len() {
        assert_eq!(stream_header(&bytes[..end]), Ok(None));
    }
    let info = stream_header(&bytes).unwrap().unwrap();
    assert_eq!(
        (info.channels, info.rate, info.offset, info.data_bytes),
        (2, 24000, 56, u32::MAX - 36)
    );
    bytes.extend([0, 128, 255, 127, 42]);
    assert_eq!(floats(&bytes[info.offset..]), [-1.0, 32767.0 / 32768.0]);
}

#[test]
fn playback_bounds_metadata_and_checks_the_extensible_encoding() {
    use moonkit_voice::wav::stream_header;
    let mut bytes = header(44100, 1);
    bytes.splice(36..36, *b"LIST\xff\xff\xff\xff");
    assert_eq!(stream_header(&bytes), Err(Error::HeaderTooLarge));
    assert_eq!(
        stream_header(&header(7999, 1)),
        Err(Error::UnsupportedRate(7999))
    );
    for channels in [0, 9] {
        assert!(matches!(
            stream_header(&header(44100, channels)),
            Err(Error::UnsupportedFormat { .. })
        ));
    }
    let mut bytes = header(48000, 2);
    bytes[16] = 40;
    bytes[20..22].copy_from_slice(&0xfffeu16.to_le_bytes());
    bytes.splice(36..36, [
        22, 0, 16, 0, 3, 0, 0, 0, 1, 0, 0, 0, 0, 0, 16, 0, 128, 0, 0, 170, 0, 56, 155, 113,
    ]);
    assert_eq!(stream_header(&bytes).unwrap().unwrap().offset, 68);
    bytes[44] = 3;
    assert!(matches!(
        stream_header(&bytes),
        Err(Error::UnsupportedFormat { .. })
    ));
}

#[test]
fn recordings_reject_unsupported_rates_before_resampling() {
    for rate in [0, 1, 7999, 192001, u32::MAX] {
        let file = Wav::new(rate, vec![1; 101]).to_bytes();
        assert_eq!(Wav::parse(&file), Err(Error::UnsupportedRate(rate)));
    }
    for rate in [8000, 192000] {
        let wav = Wav::new(rate, vec![1; 101]);
        assert_eq!(Wav::parse(&wav.to_bytes()), Ok(wav));
    }
}
