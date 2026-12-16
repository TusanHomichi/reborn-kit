use std::fs;
use std::io::{BufReader, Cursor, Read, Seek};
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
        let channels =
            NonZero::new(channels).ok_or_else(|| AudioError::Decode("zero channels".into()))?;
        let sample_rate = NonZero::new(sample_rate)
            .ok_or_else(|| AudioError::Decode("zero sample rate".into()))?;
        if !samples.len().is_multiple_of(usize::from(channels.get())) {
            return Err(AudioError::Decode("incomplete audio frame".into()));
        }
        if !samples.iter().all(|sample| sample.is_finite()) {
            return Err(AudioError::Decode("non-finite sample".into()));
        }
        Ok(Self {
            channels,
            sample_rate,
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
    if let Ok(wav) = hound::WavReader::new(&mut data)
        && wav.spec().sample_rate == 0
    {
        return Err(AudioError::Decode("zero sample rate".into()));
    }
    data.rewind()
        .map_err(|e| AudioError::Decode(e.to_string()))?;
    Ok(rodio::Decoder::builder()
        .with_data(data)
        .with_byte_len(byte_len))
}

/// Decode a short WAV or Ogg Vorbis effect, or FLAC with the `flac` feature.
pub fn decode_audio_bytes(bytes: &[u8]) -> Result<DecodedPcm, AudioError> {
    let decoder = decoder(Cursor::new(bytes.to_vec()), bytes.len() as u64)?
        .build()
        .map_err(|err| AudioError::Decode(err.to_string()))?;

    let channels = decoder.channels().get();
    let sample_rate = decoder.sample_rate().get();
    let samples = decoder.collect::<Vec<_>>();
    if samples.is_empty() {
        return Err(AudioError::Decode("empty effect".into()));
    }
    DecodedPcm::new(channels, sample_rate, samples)
}

/// Read and decode a short effect from disk.
pub fn decode_audio_file(path: &Path) -> Result<DecodedPcm, AudioError> {
    let bytes = fs::read(path).map_err(|source| AudioError::Io {
        path: path.to_path_buf(),
        source,
    })?;
    decode_audio_bytes(&bytes)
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
    first: Option<f32>,
}

impl ExternalMusicSource {
    /// Opens `path` and validates its format for bounded-memory looped streaming.
    pub fn open(path: &Path) -> Result<Self, AudioError> {
        let file = fs::File::open(path).map_err(|source| AudioError::Io {
            path: path.to_path_buf(),
            source,
        })?;
        let byte_len = file
            .metadata()
            .map_err(|source| AudioError::Io {
                path: path.to_path_buf(),
                source,
            })?
            .len();
        let mut builder = decoder(BufReader::new(file), byte_len)?.with_seekable(true);
        if let Some(ext) = path.extension().and_then(|e| e.to_str()) {
            builder = builder.with_hint(ext);
        }
        let mut decoder = builder
            .build_looped()
            .map_err(|err| AudioError::Decode(err.to_string()))?;
        // A valid header alone must not replace a currently audible song.
        let first = decoder
            .next()
            .ok_or_else(|| AudioError::Decode("empty music stream".into()))?;
        Ok(Self {
            decoder: Some(decoder),
            first: Some(first),
        })
    }

    /// Creates a non-panicking ended fallback stream if a track becomes unavailable.
    pub fn silent() -> Self {
        Self {
            decoder: None,
            first: None,
        }
    }
}

impl Iterator for ExternalMusicSource {
    type Item = f32;

    fn next(&mut self) -> Option<Self::Item> {
        self.first.take().or_else(|| self.decoder.as_mut()?.next())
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
