//! Optional Bevy audio asset adapters for [`kit_audio`] sources.
//!
//! Keeps Bevy and audio-device dependencies out of headless `kit-audio` while
//! sharing the single-use streaming, decoded PCM, and external music asset
//! boilerplate across desktop clients.

use std::num::NonZeroU32;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use bevy::audio::{AddAudioSource, Decodable};
use bevy::prelude::*;
use kit_audio::{DecodedPcm, ExternalMusicSource, PcmSampleSource, StereoStream};

/// Bevy audio asset wrapping a single-use [`StereoStream`] (for example a live
/// chip stream from [`kit_audio::live_stereo_stream`]).
///
/// The first [`Decodable::decoder`] call moves the underlying stream to Bevy's
/// audio playback thread. Any subsequent decode falls back cleanly to a silent
/// stream at the configured sample rate instead of panicking.
///
/// Always spawn infinite streams with `PlaybackSettings::ONCE` (not `LOOP`),
/// because Rodio's repeat adapter buffers playback history indefinitely.
#[derive(Asset, TypePath, Clone)]
pub struct SingleUseStreamAsset {
    stream: Arc<Mutex<Option<StereoStream>>>,
    fallback_rate: NonZeroU32,
}

impl SingleUseStreamAsset {
    /// Wraps `stream` for single-use playback, falling back to silence at
    /// `fallback_rate` if decoded more than once.
    #[must_use]
    pub fn new(stream: StereoStream, fallback_rate: NonZeroU32) -> Self {
        Self {
            stream: Arc::new(Mutex::new(Some(stream))),
            fallback_rate,
        }
    }
}

impl Decodable for SingleUseStreamAsset {
    type Decoder = StereoStream;

    fn decoder(&self) -> Self::Decoder {
        self.stream
            .lock()
            .ok()
            .and_then(|mut slot| slot.take())
            .unwrap_or_else(|| StereoStream::silent(self.fallback_rate))
    }
}

/// Bevy audio asset wrapping a cached [`DecodedPcm`] buffer (finite or looping).
///
/// Every playback instance receives its own independent [`PcmSampleSource`]
/// cursor sharing the underlying `Arc<DecodedPcm>`.
#[derive(Asset, TypePath, Clone, Debug)]
pub struct PcmAudioAsset {
    /// Decoded floating-point PCM buffer.
    pub pcm: Arc<DecodedPcm>,
    /// Whether playback loops indefinitely.
    pub looping: bool,
}

impl PcmAudioAsset {
    /// Creates a one-shot (non-looping) PCM asset.
    #[must_use]
    pub fn one_shot(pcm: Arc<DecodedPcm>) -> Self {
        Self {
            pcm,
            looping: false,
        }
    }

    /// Creates a looping PCM asset.
    #[must_use]
    pub fn looping(pcm: Arc<DecodedPcm>) -> Self {
        Self { pcm, looping: true }
    }
}

impl Decodable for PcmAudioAsset {
    type Decoder = PcmSampleSource;

    fn decoder(&self) -> Self::Decoder {
        PcmSampleSource::new(Arc::clone(&self.pcm), self.looping)
    }
}

/// Bevy audio asset for streamed external music tracks (`.ogg`, `.wav`, or
/// `.flac` when `kit-audio/flac` is enabled).
///
/// `ExternalMusicSource` loops internally without retaining played samples;
/// always spawn it with `PlaybackSettings::ONCE` (not `LOOP`) so Rodio's repeat
/// adapter does not buffer playback history.
#[derive(Asset, TypePath)]
pub struct ExternalMusicAsset {
    inner: ExternalMusicBacking,
}

enum ExternalMusicBacking {
    PreOpened(Mutex<Option<Box<ExternalMusicSource>>>),
    Path(PathBuf),
}

impl ExternalMusicAsset {
    /// Wraps an already-opened [`ExternalMusicSource`] for single-use playback.
    ///
    /// Prefer this over [`Self::from_path`] when the caller already validated
    /// and opened the track file to avoid reopening a changed pathname later.
    #[must_use]
    pub fn from_open(source: ExternalMusicSource) -> Self {
        Self {
            inner: ExternalMusicBacking::PreOpened(Mutex::new(Some(Box::new(source)))),
        }
    }

    /// Streams an external music track by opening `path` on decode.
    ///
    /// Logs a warning and falls back to [`ExternalMusicSource::silent`] if the
    /// file cannot be opened or decoded.
    #[must_use]
    pub fn from_path(path: PathBuf) -> Self {
        Self {
            inner: ExternalMusicBacking::Path(path),
        }
    }
}

impl Decodable for ExternalMusicAsset {
    type Decoder = ExternalMusicSource;

    fn decoder(&self) -> Self::Decoder {
        match &self.inner {
            ExternalMusicBacking::PreOpened(slot) => slot
                .lock()
                .ok()
                .and_then(|mut guard| guard.take())
                .map(|boxed| *boxed)
                .unwrap_or_else(ExternalMusicSource::silent),
            ExternalMusicBacking::Path(path) => match ExternalMusicSource::open(path) {
                Ok(source) => source,
                Err(err) => {
                    warn!("invalid external music stream {}: {err}", path.display());
                    ExternalMusicSource::silent()
                }
            },
        }
    }
}

/// Registers [`SingleUseStreamAsset`], [`PcmAudioAsset`], and
/// [`ExternalMusicAsset`] as Bevy audio sources.
#[derive(Debug, Default, Clone, Copy)]
pub struct KitAudioAssetsPlugin;

impl Plugin for KitAudioAssetsPlugin {
    fn build(&self, app: &mut App) {
        app.add_audio_source::<SingleUseStreamAsset>()
            .add_audio_source::<PcmAudioAsset>()
            .add_audio_source::<ExternalMusicAsset>();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn single_use_stream_asset_hands_off_once_then_falls_back_to_silence() {
        let rate = NonZeroU32::new(48_000).unwrap();
        let stream = StereoStream::new(rate, |out| out.fill(0.5));
        let asset = SingleUseStreamAsset::new(stream, rate);

        let mut first = asset.decoder();
        assert_eq!(first.next(), Some(0.5));
        assert_eq!(first.next(), Some(0.5));

        let mut second = asset.decoder();
        assert_eq!(second.next(), Some(0.0));
        assert_eq!(second.next(), Some(0.0));
    }

    #[test]
    fn pcm_audio_asset_gives_each_decoder_an_independent_cursor() {
        let pcm = Arc::new(DecodedPcm::new(1, 44_100, vec![0.1, 0.2, 0.3]).unwrap());
        let one_shot = PcmAudioAsset::one_shot(Arc::clone(&pcm));
        let mut a = one_shot.decoder();
        let mut b = one_shot.decoder();
        assert_eq!(a.next(), Some(0.1));
        assert_eq!(a.next(), Some(0.2));
        assert_eq!(b.next(), Some(0.1));
        assert_eq!(a.next(), Some(0.3));
        assert_eq!(a.next(), None);

        let looping = PcmAudioAsset::looping(pcm);
        let mut c = looping.decoder();
        assert_eq!(c.next(), Some(0.1));
        assert_eq!(c.next(), Some(0.2));
        assert_eq!(c.next(), Some(0.3));
        assert_eq!(c.next(), Some(0.1));
    }

    #[test]
    fn external_music_asset_handles_preopened_once_and_missing_path_silently() {
        let pre = ExternalMusicAsset::from_open(ExternalMusicSource::silent());
        let mut first = pre.decoder();
        assert_eq!(first.next(), None);
        let mut second = pre.decoder();
        assert_eq!(second.next(), None);

        let missing = ExternalMusicAsset::from_path(PathBuf::from(
            "/nonexistent/kit_bevy_shell_audio_test_missing.ogg",
        ));
        let mut fallback = missing.decoder();
        assert_eq!(fallback.next(), None);
    }
}
