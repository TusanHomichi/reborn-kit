//! Render a Bevy app offscreen, advance its simulation with keyboard input,
//! and read the display as packed RGB24 pixels.
//!
//! Use [`HeadlessConfig`] and [`configure_headless_app`] to create the app.
//! Attach the game's display and UI cameras to [`DisplayOutputTarget`].
//! Install the game plugins before calling [`OffscreenDriver::finish_app`].
//! For software rendering, [`create_rgb_upload_image`] and
//! [`upload_rgb24_to_rgba8_image`] provide a nearest-sampled texture.
//!
//! Each [`OffscreenDriver::step`] sends changes in the set of held keys
//! through Bevy and runs one fixed tick. [`OffscreenDriver::read_rgb24`]
//! waits for the game's readiness check and compiled pipelines to settle
//! while checking that the supplied simulation clock stays put. Call
//! [`OffscreenDriver::rerender_and_read_rgb24`] to force a fresh render.
//!
//! This workspace selects Bevy's 2D and UI features. If the application's
//! dependency graph also enables `bevy_audio`, disable `AudioPlugin` with
//! [`configure_headless_app_with`] to avoid opening an audio device.

#![forbid(unsafe_code)]
#![warn(missing_docs)]

use std::fmt;
use std::time::Duration;

pub mod app;
pub mod display;
pub mod input;
pub mod readback;
pub mod surface;

pub use app::{
    AdapterBackend, AdapterDeviceType, AdapterPolicy, AdapterReceipt, DEFAULT_FIXED_HZ,
    DEFAULT_TIMEOUT, HeadlessConfig, configure_headless_app, configure_headless_app_with,
    headless_plugins,
};
pub use display::{
    DisplayOutputTarget, PixelDisplayEntities, PixelDisplaySpec, spawn_pixel_display,
};
pub use input::KeyboardEdgeFeeder;
pub use readback::{OffscreenDriver, copy_rgb, gpu_image_ready};
pub use surface::{
    Rgb24Surface, clear_rgba8_image, create_rgb_upload_image, upload_rgb24_to_rgba8_image,
    upload_rgba8_to_rgba8_image, upload_rgba8_to_rgba8_image_with_lut,
};

/// Explicit error type returned by `kit-bevy-host` operations.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HostError {
    /// Invalid headless host configuration (bad frequency, zero timeout, or dimension overflow).
    InvalidConfig(String),
    /// A required Bevy ECS resource was not installed on the `App`.
    MissingResource(&'static str),
    /// The `RenderApp` sub-app is not present (e.g. renderer backend disabled).
    MissingRenderApp,
    /// The selected GPU adapter did not satisfy the requested [`AdapterPolicy`].
    AdapterMismatch {
        /// Policy that was required.
        policy: AdapterPolicy,
        /// Reported adapter name.
        name: String,
        /// Reported wgpu backend debug name.
        backend: String,
        /// Reported wgpu device type debug name.
        device_type: String,
    },
    /// The consumer's readiness gate returned an error.
    ReadinessGate(String),
    /// A render pipeline reported a fatal compilation error.
    PipelineFailed(String),
    /// Zero-step render preparation or re-render mutated the caller's simulation clock.
    RenderAdvancedClock {
        /// Human-readable `before -> after` clock delta.
        detail: String,
    },
    /// Render preparation did not settle within the configured timeout.
    PrepareTimeout {
        /// Configured preparation timeout.
        timeout: Duration,
    },
    /// A previous GPU readback failed after `map_async`, poisoning the staging buffer.
    DriverPoisoned {
        /// Cause of the original failure that poisoned the driver.
        reason: String,
    },
    /// The GPU display output texture was missing or had an unexpected shape/format.
    InvalidOutputTexture {
        /// Description of the mismatch.
        detail: String,
    },
    /// Synchronous GPU copy, poll, callback, or buffer mapping failed.
    ReadbackFailed {
        /// Description of the GPU readback failure.
        detail: String,
    },
    /// Readback byte slice had an invalid row pitch, dimensions, or length.
    InvalidReadbackBuffer {
        /// Description of the buffer validation error.
        detail: String,
    },
    /// CPU-to-texture surface allocation, upload, or clear failed.
    SurfaceUpload {
        /// Description of the surface error.
        detail: String,
    },
}

impl fmt::Display for HostError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidConfig(msg) => write!(f, "invalid headless host config: {msg}"),
            Self::MissingResource(name) => write!(f, "required Bevy resource missing: {name}"),
            Self::MissingRenderApp => write!(f, "RenderApp sub-app is missing"),
            Self::AdapterMismatch {
                policy,
                name,
                backend,
                device_type,
            } => write!(
                f,
                "adapter `{name}` (backend={backend}, device_type={device_type}) does not satisfy policy {policy:?}"
            ),
            Self::ReadinessGate(msg) => write!(f, "readiness gate failed: {msg}"),
            Self::PipelineFailed(msg) => write!(f, "render pipeline failed: {msg}"),
            Self::RenderAdvancedClock { detail } => {
                write!(f, "render preparation advanced simulation clock: {detail}")
            }
            Self::PrepareTimeout { timeout } => write!(
                f,
                "offscreen display and UI did not finish preparing within {timeout:?}"
            ),
            Self::DriverPoisoned { reason } => {
                write!(
                    f,
                    "offscreen driver is poisoned after prior readback failure: {reason}"
                )
            }
            Self::InvalidOutputTexture { detail } => {
                write!(f, "invalid display output texture: {detail}")
            }
            Self::ReadbackFailed { detail } => write!(f, "display readback failed: {detail}"),
            Self::InvalidReadbackBuffer { detail } => {
                write!(f, "invalid display readback buffer: {detail}")
            }
            Self::SurfaceUpload { detail } => write!(f, "surface upload failed: {detail}"),
        }
    }
}

impl std::error::Error for HostError {}
