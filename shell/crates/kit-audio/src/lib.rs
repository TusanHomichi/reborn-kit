//! Audio sources for desktop clients. The caller supplies synthesis and the
//! playback device. This crate decodes short effects into reusable buffers
//! and streams longer music without retaining previously played samples.
#![forbid(unsafe_code)]

mod external;
mod stereo;

pub use external::{
    AudioError, DecodedPcm, ExternalMusicSource, PcmSampleSource, decode_audio_bytes,
    decode_audio_file,
};
pub use rodio::Source;
pub use stereo::StereoStream;
