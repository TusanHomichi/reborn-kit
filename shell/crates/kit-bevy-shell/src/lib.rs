//! Shared Bevy desktop shell utilities for clean-room retro game engines.

#![forbid(unsafe_code)]
#![warn(missing_docs)]

pub mod pixel_font;

pub use pixel_font::{PixelFont, PixelFontMeta, build_pixel_ttf, supports_char};
