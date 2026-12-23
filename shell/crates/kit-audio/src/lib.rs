//! Audio sources, callback-owned live streams, and PCM verification utilities
//! for desktop clients. The caller supplies synthesis and the playback device.
//! This crate decodes short effects into reusable buffers, streams longer music
//! without retaining previously played samples, and provides bounded command
//! delivery for callback-owned chip renderers without depending on Bevy or any
//! audio device backend.
#![forbid(unsafe_code)]

mod external;
pub mod live;
pub mod pcm;
mod stereo;
pub mod verify;

pub use external::{
    AudioError, DecodedPcm, ExternalMusicSource, PcmSampleSource, decode_audio_bytes,
    decode_audio_file,
};
pub use live::{
    DEFAULT_MAX_COMMANDS_PER_BLOCK, DEFAULT_QUEUE_CAPACITY, LiveAudioEngine, LiveSendError,
    LiveStreamConfig, LiveStreamHandle, LiveStreamStats, live_stereo_stream,
};
pub use pcm::{
    I16_INV_SCALE, encode_wav_pcm16, encode_wav_pcm16_mono, i16_stereo_to_f32, linear_gain_percent,
    probe_offline_mix,
};
pub use rodio::Source;
pub use stereo::StereoStream;
pub use verify::{
    BlockSizeError, BlockSizeMismatch, ChannelMetrics, PcmAnalysisError, PcmMetrics,
    analyze_interleaved_pcm, analyze_pcm, analyze_stereo_pcm, pcm_f32_le_bytes, pcm_fnv1a64,
    pcm_sha256_hex, verify_block_size_invariance,
};
