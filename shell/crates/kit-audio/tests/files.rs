//! Short shared buffers and streamed file loops through the public API.

use std::{fs, path::Path};

use kit_audio::{
    AudioError, DecodedPcm, ExternalMusicSource, Source, decode_audio_bytes, decode_audio_file,
};

fn wave(samples: &[i16]) -> Vec<u8> {
    let len = (2 * samples.len()) as u32;
    let mut wav = b"RIFF".to_vec();
    wav.extend_from_slice(&(36 + len).to_le_bytes());
    wav.extend_from_slice(b"WAVEfmt ");
    wav.extend_from_slice(&16_u32.to_le_bytes());
    wav.extend_from_slice(&1_u16.to_le_bytes()); // Linear integer PCM.
    wav.extend_from_slice(&1_u16.to_le_bytes());
    wav.extend_from_slice(&22_050_u32.to_le_bytes());
    wav.extend_from_slice(&44_100_u32.to_le_bytes());
    wav.extend_from_slice(&2_u16.to_le_bytes());
    wav.extend_from_slice(&16_u16.to_le_bytes());
    wav.extend_from_slice(b"data");
    wav.extend_from_slice(&len.to_le_bytes());
    wav.extend(samples.iter().flat_map(|sample| sample.to_le_bytes()));
    wav
}

#[test]
fn disk_loops_preserve_the_first_sample_and_reuse_the_open_track() {
    let tmp = tempfile::tempdir().unwrap();
    let path = tmp.path().join("loop.wav");
    let bytes = wave(&[8192, -8192, 16384, -16384]);
    fs::write(&path, &bytes).unwrap();
    let pcm = decode_audio_bytes(&bytes).unwrap();
    assert_eq!(decode_audio_file(&path).unwrap(), pcm);
    assert_eq!((pcm.channels(), pcm.sample_rate()), (1, 22_050));
    assert_eq!(pcm.samples(), [0.25, -0.25, 0.5, -0.5]);

    let source = ExternalMusicSource::open(&path).unwrap();
    assert_eq!(source.channels().get(), 1);
    assert_eq!(source.sample_rate().get(), 22_050);
    assert!(source.total_duration().is_none());
    #[cfg(unix)]
    fs::remove_file(&path).unwrap();
    assert_eq!(source.take(12).collect::<Vec<_>>(), pcm.samples().repeat(3));
}

// Both files encode 2,048 mono samples at 16 kHz generated with libsndfile
// 1.2.2 from round(12288 * sin(2*pi*(i+4)/32)). No client assets are needed.
fn compressed_track(bytes: &[u8], name: &str) {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join(name);
    fs::write(&path, bytes).unwrap();
    let pcm = decode_audio_bytes(bytes).unwrap();
    assert_eq!(pcm.sample_rate(), 16_000);
    assert_eq!(pcm.channels(), 1);
    let samples = pcm.samples();
    assert!(samples.len() >= 2048);
    assert!(samples.iter().all(|v| v.is_finite()));
    assert!(samples.iter().any(|v| *v > 0.3));
    assert_eq!(decode_audio_file(&path).unwrap().samples(), samples);
    let mut stream = ExternalMusicSource::open(&path).unwrap();
    assert_eq!(stream.sample_rate().get(), 16_000);
    assert_eq!(stream.channels().get(), 1);
    for i in 0..=2 * samples.len() {
        let value = stream.next().expect("compressed track must keep looping");
        assert_eq!(
            value.to_bits(),
            samples[i % samples.len()].to_bits(),
            "sample {i}"
        );
    }
}

#[test]
fn vorbis_stream_loops_the_same_frames_as_the_buffered_decoder() {
    compressed_track(include_bytes!("synthetic/tone.ogg"), "tone.ogg");
}

#[cfg(feature = "flac")]
#[test]
fn flac_stream_loops_the_same_frames_as_the_buffered_decoder() {
    compressed_track(include_bytes!("synthetic/tone.flac"), "tone.flac");
}

fn format_wave(channels: u16, rate: u32, frames: usize) -> Vec<u8> {
    let mut bytes = wave(&vec![1; frames * usize::from(channels)]);
    bytes[22..24].copy_from_slice(&channels.to_le_bytes());
    bytes[24..28].copy_from_slice(&rate.to_le_bytes());
    bytes[28..32].copy_from_slice(&(rate * 2 * u32::from(channels)).to_le_bytes());
    bytes[32..34].copy_from_slice(&(2 * channels).to_le_bytes());
    bytes
}

fn reject_effect_and_track(bytes: &[u8]) {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("bad.wav");
    fs::write(&path, bytes).unwrap();
    assert!(matches!(
        ExternalMusicSource::open(&path),
        Err(AudioError::Decode(_))
    ));
    assert!(matches!(
        decode_audio_bytes(bytes),
        Err(AudioError::Decode(_))
    ));
    assert!(matches!(
        decode_audio_file(&path),
        Err(AudioError::Decode(_))
    ));
}

#[test]
fn truncated_tracks_cannot_loop_across_a_partial_frame() {
    let mut bytes = format_wave(2, 44_100, 1);
    bytes.truncate(bytes.len() - 2);
    reject_effect_and_track(&bytes);
    // Keep an audible first frame. Neither the file nor the RIFF size
    // contains the data chunk's claimed number of samples.
    let mut oversized = wave(&[8192]);
    oversized[40..44].copy_from_slice(&(u32::MAX - 1).to_le_bytes());
    reject_effect_and_track(&oversized);
}

#[test]
fn invalid_resampling_formats_never_reach_the_device() {
    for (channels, rate) in [
        (1, 1_000_000_001),
        (1, 100_001),
        (32_767, 1),
        (9, 44_100),
        (1, 1),
    ] {
        let bytes = format_wave(channels, rate, 1);
        reject_effect_and_track(&bytes);
        assert!(DecodedPcm::new(channels, rate, vec![0.0; usize::from(channels)]).is_err());
    }
    for rate in [
        8_000, 11_025, 16_000, 22_050, 32_000, 44_100, 48_000, 88_200, 96_000, 176_400, 192_000,
    ] {
        let bytes = format_wave(2, rate, 1);
        assert_eq!(decode_audio_bytes(&bytes).unwrap().sample_rate(), rate);
    }
}

#[test]
fn ratios_that_overflow_at_32khz_or_high_resolution_outputs_are_refused() {
    for rate in [191_997, 22_369] {
        assert!(DecodedPcm::new(1, rate, vec![0.25]).is_err());
        reject_effect_and_track(&format_wave(1, rate, 1));
    }
}

#[test]
fn extreme_finite_samples_cannot_overflow_linear_interpolation() {
    for value in [f32::MAX, 3.0e37] {
        let samples = [-value, -value, value, value];
        assert!(DecodedPcm::new(2, 44_100, samples.to_vec()).is_err());
        reject_effect_and_track(&float_wave(&samples));
        reject_effect_and_track(&float_wave(&[0.0, value]));
    }
}

fn float_wave(samples: &[f32]) -> Vec<u8> {
    let mut bytes = format_wave(2, 44_100, samples.len());
    bytes[20..22].copy_from_slice(&3_u16.to_le_bytes());
    bytes[28..32].copy_from_slice(&(44_100_u32 * 8).to_le_bytes());
    bytes[32..34].copy_from_slice(&8_u16.to_le_bytes());
    bytes[34..36].copy_from_slice(&32_u16.to_le_bytes());
    for (out, sample) in bytes[44..].as_chunks_mut::<4>().0.iter_mut().zip(samples) {
        out.copy_from_slice(&sample.to_le_bytes());
    }
    bytes
}

#[test]
fn nonfinite_music_is_refused_in_either_channel_or_stopped_during_streaming() {
    for value in [f32::NAN, f32::INFINITY, f32::NEG_INFINITY] {
        reject_effect_and_track(&float_wave(&[0.25, value]));
        reject_effect_and_track(&float_wave(&[value, 0.25]));
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("late.wav");
        fs::write(&path, float_wave(&[0.5, 0.25, value, 0.75])).unwrap();
        let mut track = ExternalMusicSource::open(&path).unwrap();
        assert_eq!(track.next(), Some(0.5));
        assert_eq!(track.next(), Some(0.25));
        assert_eq!(track.next(), None);
        assert_eq!(track.next(), None);
        assert_eq!(track.current_span_len(), Some(0));
    }
}

#[test]
fn short_effect_input_limit_does_not_limit_streamed_music() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("long.wav");
    fs::write(&path, wave(&[8192])).unwrap();
    let file = fs::OpenOptions::new().write(true).open(&path).unwrap();
    file.set_len(64 * 1024 * 1024 + 1).unwrap();
    drop(file);
    assert!(matches!(
        decode_audio_file(&path),
        Err(AudioError::Decode(_))
    ));
    assert_eq!(ExternalMusicSource::open(&path).unwrap().next(), Some(0.25));
}

fn check_missing(path: &Path) {
    for err in [
        decode_audio_file(path).err().unwrap(),
        ExternalMusicSource::open(path).err().unwrap(),
    ] {
        let AudioError::Io { path: tried, .. } = err else {
            panic!("missing I/O error")
        };
        assert_eq!(tried, path);
    }
}

#[test]
fn empty_or_invalid_tracks_fail_before_the_first_pull() {
    let tmp = tempfile::tempdir().unwrap();
    let path = tmp.path().join("invalid.wav");
    check_missing(&path);
    let mut invalid_rate = wave(&[1, 2]);
    invalid_rate[24..32].fill(0);
    for bytes in [vec![], b"not a sound".to_vec(), wave(&[]), invalid_rate] {
        fs::write(&path, &bytes).unwrap();
        assert!(matches!(
            decode_audio_file(&path),
            Err(AudioError::Decode(_))
        ));
        assert!(matches!(
            ExternalMusicSource::open(&path),
            Err(AudioError::Decode(_))
        ));
    }
    let mut ended = ExternalMusicSource::silent();
    assert_eq!(ended.next(), None);
    assert_eq!(ended.current_span_len(), Some(0));
}
