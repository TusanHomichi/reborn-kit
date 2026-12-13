//! Shared viewport fit scaling, pixel-aspect sizing, and camera-axis clamping.
//!
//! Each engine keeps its own native frame dimensions, CRT pixel aspect ratios,
//! minimum continuous scale, widescreen expansion policy, and output-rect
//! rounding. This crate provides only the geometry arithmetic shared by
//! independent engines, preserving exact `f32` evaluation order and carrying
//! no engine or external dependencies.

#![forbid(unsafe_code)]

/// Two-dimensional width and height in logical or display pixels.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Size {
    /// Horizontal extent.
    pub width: f32,
    /// Vertical extent.
    pub height: f32,
}

impl Size {
    /// Constructs a [`Size`] from width and height.
    #[must_use]
    pub const fn new(width: f32, height: f32) -> Self {
        Self { width, height }
    }

    /// Scales the horizontal extent by `pixel_aspect_x` to convert logical
    /// pixels into display-space proportions (`width * pixel_aspect_x`).
    ///
    /// Square pixels use `1.0`; non-square CRT presets supply their own ratio.
    #[must_use]
    pub fn with_pixel_aspect_x(self, pixel_aspect_x: f32) -> Self {
        Self {
            width: self.width * pixel_aspect_x,
            height: self.height,
        }
    }
}

/// How a reference frame scales to fit the output window.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Scaling {
    /// Continuous fit, clamped below by `min_scale`.
    Fit {
        /// Lower bound applied to the fitted scale factor.
        min_scale: f32,
    },
    /// Whole integer multiples (`floor`), at least `1.0`.
    Integer,
}

/// Computes the uniform scale factor that fits `reference` inside `window`.
///
/// Window and reference dimensions are floored at `1.0` so zero or negative
/// extents cannot divide by zero. Apply any non-square horizontal pixel aspect
/// ratio to `reference` first with [`Size::with_pixel_aspect_x`].
///
/// Evaluation order:
/// `raw = (window.width.max(1.0) / reference.width.max(1.0)).min(window.height.max(1.0) / reference.height.max(1.0))`,
/// then `raw.max(min_scale)` for [`Scaling::Fit`] or `raw.floor().max(1.0)`
/// for [`Scaling::Integer`].
#[must_use]
pub fn fit_scale(window: Size, reference: Size, scaling: Scaling) -> f32 {
    let win_w = window.width.max(1.0);
    let win_h = window.height.max(1.0);
    let ref_w = reference.width.max(1.0);
    let ref_h = reference.height.max(1.0);
    let raw = (win_w / ref_w).min(win_h / ref_h);
    match scaling {
        Scaling::Fit { min_scale } => raw.max(min_scale),
        Scaling::Integer => raw.floor().max(1.0),
    }
}

/// Bounds for clamping a camera center along one axis inside `[0, map_span]`.
///
/// Named fields avoid swapping view and map spans across callers that use
/// different argument orders.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct AxisClamp {
    /// Visible span of the viewport along this axis.
    pub view_span: f32,
    /// Total extent of the map along this axis.
    pub map_span: f32,
}

impl AxisClamp {
    /// Clamps `center` inside `[0, map_span]`.
    ///
    /// When `map_span <= view_span`, centers the camera at `map_span * 0.5`.
    /// Otherwise clamps to `[view_span * 0.5, map_span - view_span * 0.5]`.
    #[must_use]
    pub fn clamp(self, center: f32) -> f32 {
        if self.map_span <= self.view_span {
            self.map_span * 0.5
        } else {
            let half = self.view_span * 0.5;
            center.clamp(half, self.map_span - half)
        }
    }
}
