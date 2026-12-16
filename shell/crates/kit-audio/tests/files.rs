//! Short shared buffers and streamed file loops through the public API.

use std::{fs, path::Path};

use kit_audio::{AudioError, ExternalMusicSource, Source, decode_audio_bytes, decode_audio_file};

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
