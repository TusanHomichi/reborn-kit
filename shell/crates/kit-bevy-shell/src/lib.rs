//! Shared Bevy desktop shell utilities for clean-room retro game engines.

#![forbid(unsafe_code)]
#![warn(missing_docs)]

#[cfg(feature = "audio")]
pub mod audio;
pub mod pixel_font;

#[cfg(feature = "audio")]
pub use audio::{ExternalMusicAsset, KitAudioAssetsPlugin, PcmAudioAsset, SingleUseStreamAsset};
pub use pixel_font::{PixelFont, PixelFontMeta, build_pixel_ttf, supports_char};
