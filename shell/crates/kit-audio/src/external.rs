use std::fs;
use std::io::{BufReader, Cursor, Read, Seek, SeekFrom};
use std::num::NonZero;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use rodio::Source;
use thiserror::Error;

/// Errors returned while opening or decoding an audio file.
#[derive(Debug, Error)]
pub enum AudioError {
    /// The file could not be opened or read.
    #[error("audio I/O error at {path}: {source}")]
    Io {
        /// Requested file.
        path: PathBuf,
        #[source]
        /// Underlying filesystem error.
        source: std::io::Error,
    },
    /// No enabled decoder could read the stream.
    #[error("failed to decode audio stream: {0}")]
    Decode(String),
}

// At most 64 MiB apiece of input and cached f32 samples for short effects.
// Tracks stream from the open file and do not have a duration limit.
const EFFECT_BYTES: usize = 64 * 1024 * 1024;
const EFFECT_SAMPLES: usize = EFFECT_BYTES / size_of::<f32>();

fn check_format(channels: u16, rate: u32) -> Result<(), AudioError> {
    if !(1..=8).contains(&channels) || !(2_400..=192_000).contains(&rate) {
        return Err(AudioError::Decode(format!(
            "unsupported format: {channels} channels at {rate} Hz"
        )));
    }

    // Rodio 0.22 interpolates with a u32 product of the reduced input
    // rate and output phase. Reject ratios that overflow at common device
    // rates, while keeping e.g. 96 and 192 kHz recordings playable.
    for output in [
        22_050, 24_000, 32_000, 44_100, 48_000, 64_000, 88_200, 96_000, 128_000, 176_400, 192_000,
        352_800, 384_000,
    ] {
        let (mut divisor, mut rem) = (rate, output);
        while rem != 0 {
            (divisor, rem) = (rem, divisor % rem);
        }
        if (rate / divisor).checked_mul(output / divisor - 1).is_none() {
            return Err(AudioError::Decode(format!(
                "unsafe resampling ratio: {rate} to {output} Hz"
            )));
        }
    }
    Ok(())
}

// Rodio's linear interpolation first subtracts two samples and then
// multiplies by a u32 phase before dividing by the rate. Keep a factor
// of two in reserve even for opposite signs and the largest numerator.
fn playable(sample: f32) -> bool {
    sample.abs() <= f32::MAX / (4.0 * u32::MAX as f32)
}

fn next_sample(src: &mut impl Source) -> Option<Result<f32, AudioError>> {
    let format = (src.channels(), src.sample_rate());
    let sample = src.next()?;
    // A chained stream can switch links during any read, even the first.
    Some(if format != (src.channels(), src.sample_rate()) {
        Err(AudioError::Decode(
            "audio format changed during playback".into(),
        ))
    } else if !playable(sample) {
        Err(AudioError::Decode("unplayable audio sample".into()))
    } else {
        Ok(sample)
    })
}

/// Decoded interleaved floating-point PCM buffer ready for client playback or caching.
#[derive(Debug, Clone, PartialEq)]
pub struct DecodedPcm {
    channels: rodio::ChannelCount,
    sample_rate: rodio::SampleRate,
    samples: Vec<f32>,
}

impl DecodedPcm {
    /// Construct PCM from complete frames, including a zero-length effect.
    /// Reject invalid formats before a playback thread can consume them.
    pub fn new(channels: u16, sample_rate: u32, samples: Vec<f32>) -> Result<Self, AudioError> {
        check_format(channels, sample_rate)?;
        if !samples.len().is_multiple_of(usize::from(channels)) {
            return Err(AudioError::Decode("incomplete audio frame".into()));
        }
        if !samples.iter().all(|&sample| playable(sample)) {
            return Err(AudioError::Decode("unplayable audio sample".into()));
        }
        Ok(Self {
            channels: NonZero::new(channels).expect("checked channel count"),
            sample_rate: NonZero::new(sample_rate).expect("checked sample rate"),
            samples,
        })
    }

    /// Number of interleaved channels.
    #[must_use]
    pub fn channels(&self) -> u16 {
        self.channels.get()
    }

    /// Frames per second.
    #[must_use]
    pub fn sample_rate(&self) -> u32 {
        self.sample_rate.get()
    }

    /// Samples in channel order for successive complete frames.
    #[must_use]
    pub fn samples(&self) -> &[f32] {
        &self.samples
    }
}

// Hound accepts a WAV header with both rate fields zero. Rodio 0.22.2
// uses that rate as a divisor during decoder construction. Probe through
// the same parser, leaving the other formats to their normal decoders.
fn decoder<R: Read + Seek + Send + Sync + 'static>(
    mut data: R,
    byte_len: u64,
) -> Result<rodio::decoder::DecoderBuilder<R>, AudioError> {
    if let Ok(wav) = hound::WavReader::new(&mut data) {
        let spec = wav.spec();
        check_format(spec.channels, spec.sample_rate)?;
        // Hound leaves the cursor just past the data chunk's u32 length.
        // Use the byte count directly, including any sample container padding.
        let reader = wav.into_inner();
        let mut size = [0; 4];
        let offset = reader
            .seek(SeekFrom::Current(-4))
            .and_then(|offset| reader.read_exact(&mut size).map(|()| offset + 4))
            .map_err(|err| AudioError::Decode(err.to_string()))?;
        if u64::from(u32::from_le_bytes(size)) > byte_len.saturating_sub(offset) {
            return Err(AudioError::Decode("truncated WAV payload".into()));
        }
    }
    data.rewind()
        .map_err(|e| AudioError::Decode(e.to_string()))?;
    Ok(rodio::Decoder::builder()
        .with_data(data)
        .with_byte_len(byte_len))
}

/// Decode a short WAV or Ogg Vorbis effect, or FLAC with the `flac` feature.
pub fn decode_audio_bytes(bytes: &[u8]) -> Result<DecodedPcm, AudioError> {
    if bytes.len() > EFFECT_BYTES {
        return Err(AudioError::Decode("effect input too large".into()));
    }
    decode_effect(Cursor::new(bytes.to_vec()), bytes.len() as u64)
}

fn decode_effect<R: Read + Seek + Send + Sync + 'static>(
    data: R,
    byte_len: u64,
) -> Result<DecodedPcm, AudioError> {
    if byte_len > EFFECT_BYTES as u64 {
        return Err(AudioError::Decode("effect input too large".into()));
    }
    let mut decoder = decoder(data, byte_len)?
        .build()
        .map_err(|err| AudioError::Decode(err.to_string()))?;
    let channels = decoder.channels().get();
    let sample_rate = decoder.sample_rate().get();
    check_format(channels, sample_rate)?;
    let samples = collect_samples(
        std::iter::from_fn(|| next_sample(&mut decoder)),
        EFFECT_SAMPLES,
    )?;
    DecodedPcm::new(channels, sample_rate, samples)
}

fn collect_samples(
    decoder: impl Iterator<Item = Result<f32, AudioError>>,
    limit: usize,
) -> Result<Vec<f32>, AudioError> {
    // Header-derived size hints do not authorize an allocation.
    let mut samples = Vec::new();
    for sample in decoder {
        if samples.len() == limit {
            return Err(AudioError::Decode("decoded effect too large".into()));
        }
        samples.push(sample?);
    }
    if samples.is_empty() {
        return Err(AudioError::Decode("empty effect".into()));
    }
    Ok(samples)
}

fn open_file(path: &Path) -> Result<(BufReader<fs::File>, u64), AudioError> {
    let io = |source| AudioError::Io {
        path: path.to_path_buf(),
        source,
    };
    let file = fs::File::open(path).map_err(io)?;
    let byte_len = file.metadata().map_err(io)?.len();
    Ok((BufReader::new(file), byte_len))
}

/// Read and decode a short effect from disk.
pub fn decode_audio_file(path: &Path) -> Result<DecodedPcm, AudioError> {
    let (reader, len) = open_file(path)?;
    decode_effect(reader, len)
}

/// Finite or looping [`rodio::Source`] backed by decoded interleaved [`DecodedPcm`] samples.
pub struct PcmSampleSource {
    pcm: Arc<DecodedPcm>,
    cursor: usize,
    looping: bool,
}

impl PcmSampleSource {
    /// Read a shared buffer from its first sample with an independent cursor.
    pub fn new(pcm: Arc<DecodedPcm>, looping: bool) -> Self {
        Self {
            pcm,
            cursor: 0,
            looping,
        }
    }
}

impl Iterator for PcmSampleSource {
    type Item = f32;

    fn next(&mut self) -> Option<Self::Item> {
        if self.pcm.samples.is_empty() {
            return None;
        }
        if self.cursor >= self.pcm.samples.len() {
            if self.looping {
                self.cursor = 0;
            } else {
                return None;
            }
        }
        let sample = self.pcm.samples[self.cursor];
        self.cursor += 1;
        Some(sample)
    }

    fn size_hint(&self) -> (usize, Option<usize>) {
        if self.looping && !self.pcm.samples.is_empty() {
            // Adapters may scale this lower bound by a sample-rate or channel ratio.
            (0, None)
        } else {
            let remaining = self.pcm.samples.len() - self.cursor;
            (remaining, Some(remaining))
        }
    }
}

impl Source for PcmSampleSource {
    fn current_span_len(&self) -> Option<usize> {
        if self.pcm.samples.is_empty() || (!self.looping && self.cursor >= self.pcm.samples.len()) {
            Some(0)
        } else if self.looping {
            None
        } else {
            Some(self.pcm.samples.len())
        }
    }

    fn channels(&self) -> rodio::ChannelCount {
        self.pcm.channels
    }

    fn sample_rate(&self) -> rodio::SampleRate {
        self.pcm.sample_rate
    }

    fn total_duration(&self) -> Option<Duration> {
        None
    }
}

/// A looping source backed by an open file. It seeks instead of caching the track.
pub struct ExternalMusicSource {
    decoder: Option<rodio::decoder::LoopedDecoder<BufReader<fs::File>>>,
    first: std::vec::IntoIter<f32>,
}

impl ExternalMusicSource {
    /// Opens `path` and validates its format for bounded-memory looped streaming.
    pub fn open(path: &Path) -> Result<Self, AudioError> {
        let (file, byte_len) = open_file(path)?;
        let mut builder = decoder(file, byte_len)?.with_seekable(true);
        if let Some(ext) = path.extension().and_then(|e| e.to_str()) {
            builder = builder.with_hint(ext);
        }
        let mut decoder = builder
            .build_looped()
            .map_err(|err| AudioError::Decode(err.to_string()))?;
        // A valid header alone must not replace a currently audible song.
        let channels = decoder.channels().get();
        check_format(channels, decoder.sample_rate().get())?;
        let mut first = Vec::with_capacity(usize::from(channels));
        for _ in 0..channels {
            let sample = next_sample(&mut decoder)
                .ok_or_else(|| AudioError::Decode("incomplete first music frame".into()))??;
            first.push(sample);
        }
        Ok(Self {
            decoder: Some(decoder),
            first: first.into_iter(),
        })
    }

    /// Creates a non-panicking ended fallback stream if a track becomes unavailable.
    pub fn silent() -> Self {
        Self {
            decoder: None,
            first: Vec::new().into_iter(),
        }
    }
}

impl Iterator for ExternalMusicSource {
    type Item = f32;

    fn next(&mut self) -> Option<Self::Item> {
        if let Some(sample) = self.first.next() {
            return Some(sample);
        }
        if let Some(Ok(sample)) = next_sample(self.decoder.as_mut()?) {
            return Some(sample);
        }
        self.decoder = None;
        None
    }
}

impl Source for ExternalMusicSource {
    fn current_span_len(&self) -> Option<usize> {
        self.decoder
            .as_ref()
            .map_or(Some(0), Source::current_span_len)
    }

    fn channels(&self) -> rodio::ChannelCount {
        self.decoder.as_ref().map_or_else(
            || NonZero::new(2).expect("stereo channels non-zero"),
            Source::channels,
        )
    }

    fn sample_rate(&self) -> rodio::SampleRate {
        self.decoder.as_ref().map_or_else(
            || NonZero::new(44_100).expect("sample rate non-zero"),
            Source::sample_rate,
        )
    }

    fn total_duration(&self) -> Option<Duration> {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_format_change_with_the_first_sample_fails_closed() {
        struct Changed(bool);
        impl Iterator for Changed {
            type Item = f32;
            fn next(&mut self) -> Option<f32> {
                self.0 = true;
                Some(0.5)
            }
        }
        impl Source for Changed {
            fn channels(&self) -> rodio::ChannelCount {
                NonZero::new(1).unwrap()
            }
            fn sample_rate(&self) -> rodio::SampleRate {
                NonZero::new(if self.0 { 1_000_000_001 } else { 44_100 }).unwrap()
            }
            fn current_span_len(&self) -> Option<usize> {
                None
            }
            fn total_duration(&self) -> Option<Duration> {
                None
            }
        }
        let mut src = Changed(false);
        assert!(matches!(
            next_sample(&mut src),
            Some(Err(AudioError::Decode(_)))
        ));
    }

    #[test]
    fn short_effects_ignore_size_hints_and_stop_at_the_limit() {
        struct Short(bool);
        impl Iterator for Short {
            type Item = f32;
            fn next(&mut self) -> Option<f32> {
                std::mem::take(&mut self.0).then_some(0.5)
            }
            fn size_hint(&self) -> (usize, Option<usize>) {
                (usize::MAX, None)
            }
        }
        assert_eq!(collect_samples(Short(true).map(Ok), 1).unwrap(), [0.5]);
        assert!(collect_samples([0.0, 0.25].into_iter().map(Ok), 1).is_err());
    }
}
