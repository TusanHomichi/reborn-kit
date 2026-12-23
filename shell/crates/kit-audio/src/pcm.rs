//! Shared PCM conversion, WAV encoding, linear gain, and offline mixer probe
//! utilities (Bevy-free, audio-device-free).

use std::io::Cursor;

use hound::{SampleFormat, WavSpec, WavWriter};
use rodio::{Player, Source};

use crate::AudioError;

/// Reciprocal of `32_768.0` used to normalize signed 16-bit PCM into `[-1.0, 1.0)`.
pub const I16_INV_SCALE: f32 = 1.0 / 32_768.0;

/// Converts `i16` stereo frames into interleaved `f32` samples in `[-1.0, 1.0)`
/// using `1.0 / 32_768.0` scaling.
///
/// Writes `min(input.len(), out.len() / 2)` stereo pairs and zeroes any
/// trailing odd sample when `out.len()` is odd. Returns the number of stereo
/// frames written.
pub fn i16_stereo_to_f32(input: &[[i16; 2]], out: &mut [f32]) -> usize {
    let frames = input.len().min(out.len() / 2);
    for (i, &[l, r]) in input[..frames].iter().enumerate() {
        out[i * 2] = f32::from(l) * I16_INV_SCALE;
        out[i * 2 + 1] = f32::from(r) * I16_INV_SCALE;
    }
    if out.len() % 2 == 1 {
        out[out.len() - 1] = 0.0;
    }
    frames
}

/// Encodes interleaved signed 16-bit PCM samples as a standard RIFF/WAVE byte
/// buffer.
///
/// # Errors
///
/// Returns [`AudioError::Decode`] if `channels == 0`, `sample_rate == 0`,
/// `samples.len()` is not a multiple of `channels`, or WAV finalization fails.
pub fn encode_wav_pcm16(
    channels: u16,
    sample_rate: u32,
    samples: &[i16],
) -> Result<Vec<u8>, AudioError> {
    if channels == 0 {
        return Err(AudioError::Decode(
            "WAV channel count must be non-zero".to_owned(),
        ));
    }
    if sample_rate == 0 {
        return Err(AudioError::Decode(
            "WAV sample rate must be non-zero".to_owned(),
        ));
    }
    if !samples.len().is_multiple_of(usize::from(channels)) {
        return Err(AudioError::Decode(format!(
            "WAV sample count {} is not divisible by channel count {channels}",
            samples.len()
        )));
    }
    let Some(block_align) = channels.checked_mul(2) else {
        return Err(AudioError::Decode(format!(
            "WAV channel count {channels} overflows 16-bit block alignment"
        )));
    };
    if sample_rate.checked_mul(u32::from(block_align)).is_none() {
        return Err(AudioError::Decode(format!(
            "WAV sample rate {sample_rate} with {channels} channels overflows 32-bit byte rate"
        )));
    }
    let Some(data_bytes) = samples.len().checked_mul(2) else {
        return Err(AudioError::Decode(
            "WAV sample payload overflows size".to_owned(),
        ));
    };
    if data_bytes
        .checked_add(36)
        .is_none_or(|total| total > u32::MAX as usize)
    {
        return Err(AudioError::Decode(
            "WAV payload exceeds 32-bit RIFF chunk limit".to_owned(),
        ));
    }
    let spec = WavSpec {
        channels,
        sample_rate,
        bits_per_sample: 16,
        sample_format: SampleFormat::Int,
    };
    let mut cursor = Cursor::new(Vec::with_capacity(44 + samples.len() * 2));
    {
        let mut writer = WavWriter::new(&mut cursor, spec)
            .map_err(|e| AudioError::Decode(format!("WAV header failed: {e}")))?;
        for &sample in samples {
            writer
                .write_sample(sample)
                .map_err(|e| AudioError::Decode(format!("WAV write failed: {e}")))?;
        }
        writer
            .finalize()
            .map_err(|e| AudioError::Decode(format!("WAV finalize failed: {e}")))?;
    }
    Ok(cursor.into_inner())
}

/// Encodes mono signed 16-bit PCM samples as a standard RIFF/WAVE byte buffer.
///
/// # Errors
///
/// See [`encode_wav_pcm16`].
pub fn encode_wav_pcm16_mono(sample_rate: u32, samples: &[i16]) -> Result<Vec<u8>, AudioError> {
    encode_wav_pcm16(1, sample_rate, samples)
}

/// Computes linear gain from two `0..=100` percentage sliders (each clamped to
/// `100` before conversion).
#[must_use]
pub fn linear_gain_percent(master_pct: u8, channel_pct: u8) -> f32 {
    let m = f32::from(master_pct.min(100)) / 100.0;
    let c = f32::from(channel_pct.min(100)) / 100.0;
    m * c
}

/// Pulls up to `sample_count` mixed `f32` samples from `source` through an
/// offline `rodio::Player` at `volume` without opening an audio output device.
///
/// Useful for self-checks and headless host audio probes without requiring
/// callers to depend on `rodio` directly.
#[must_use]
pub fn probe_offline_mix<S>(source: S, volume: f32, sample_count: usize) -> Vec<f32>
where
    S: Source<Item = f32> + Send + 'static,
{
    let (player, mut queue) = Player::new();
    player.set_volume(volume);
    player.append(source);
    let out: Vec<f32> = queue.by_ref().take(sample_count).collect();
    drop(player);
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{PcmSampleSource, decode_audio_bytes};
    use std::sync::Arc;

    #[test]
    fn converts_i16_stereo_and_zeroes_odd_tail() {
        let input = [[i16::MIN, 0], [16_384, -16_384]];
        let mut out = [99.0_f32; 5];
        assert_eq!(i16_stereo_to_f32(&input, &mut out), 2);
        assert_eq!(out, [-1.0, 0.0, 0.5, -0.5, 0.0]);
    }

    #[test]
    fn encodes_wav_round_tripping_through_decoder_and_rejects_bad_args() {
        let samples = [0i16, 16_384, -16_384, 8_192];
        let wav = encode_wav_pcm16_mono(44_100, &samples).expect("encode mono wav");
        let decoded = decode_audio_bytes(&wav).expect("decode generated wav");
        assert_eq!(decoded.channels(), 1);
        assert_eq!(decoded.sample_rate(), 44_100);
        assert_eq!(decoded.samples().len(), 4);
        assert!((decoded.samples()[1] - 0.5).abs() < 1e-4);

        assert!(encode_wav_pcm16(0, 44_100, &samples).is_err());
        assert!(encode_wav_pcm16(2, 0, &samples).is_err());
        assert!(encode_wav_pcm16(2, 44_100, &[0, 1, 2]).is_err());
        assert!(encode_wav_pcm16(2, u32::MAX, &[]).is_err());
        assert!(encode_wav_pcm16(u16::MAX, 44_100, &[]).is_err());
    }

    #[test]
    fn computes_clamped_linear_gain_and_probes_offline_mix() {
        assert_eq!(linear_gain_percent(0, 100), 0.0);
        assert_eq!(linear_gain_percent(100, 100), 1.0);
        assert_eq!(linear_gain_percent(200, 50), 0.5);

        let wav = encode_wav_pcm16_mono(44_100, &[16_384; 64]).expect("wav");
        let pcm = Arc::new(decode_audio_bytes(&wav).expect("decode"));
        let mixed = probe_offline_mix(PcmSampleSource::new(pcm, false), 0.5, 32);
        assert_eq!(mixed.len(), 32);
        assert!(mixed.iter().all(|s| s.is_finite()));
        assert!((mixed[0] - 0.25).abs() < 1e-4);
    }
}
