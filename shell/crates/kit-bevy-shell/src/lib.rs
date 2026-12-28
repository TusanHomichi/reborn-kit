//! Shared Bevy desktop shell utilities for clean-room retro game engines.

#![forbid(unsafe_code)]
#![warn(missing_docs)]

#[cfg(feature = "audio")]
pub mod audio;
pub mod pixel_font;
pub mod presentation;
pub mod window;

#[cfg(feature = "audio")]
pub use audio::{ExternalMusicAsset, KitAudioAssetsPlugin, PcmAudioAsset, SingleUseStreamAsset};
pub use pixel_font::{PixelFont, PixelFontMeta, build_pixel_ttf, supports_char};
pub use presentation::{ShaderOverrides, ThemePalette, rgba8_to_color};
pub use window::{WindowSpec, quit_shortcut_pressed};
