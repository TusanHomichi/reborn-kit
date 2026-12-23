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

/// Centered output viewport rectangle in physical window pixels.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PixelRect {
    /// Horizontal offset from the window's top-left corner.
    pub x: u32,
    /// Vertical offset from the window's top-left corner.
    pub y: u32,
    /// Clamped viewport width (at least `1`).
    pub width: u32,
    /// Clamped viewport height (at least `1`).
    pub height: u32,
}

/// Computes a centered output rectangle fitting `reference` inside a physical
/// `window` of `(width, height)` pixels.
///
/// - Returns `None` when `window` has zero extent or `reference` is non-finite
///   or non-positive.
/// - Apply any non-square horizontal pixel aspect ratio to `reference` first
///   with [`Size::with_pixel_aspect_x`].
/// - When [`Scaling::Integer`] produces a target larger than `window` (for
///   example a window manager shrunk the window below `1x`), automatically
///   falls back to [`Scaling::Fit`] with `fallback_min_scale` so output bounds
///   never exceed `window`.
#[must_use]
pub fn fit_rect(
    window: (u32, u32),
    reference: Size,
    scaling: Scaling,
    fallback_min_scale: f32,
) -> Option<PixelRect> {
    let (win_w, win_h) = window;
    if win_w == 0
        || win_h == 0
        || !reference.width.is_finite()
        || !reference.height.is_finite()
        || reference.width <= 0.0
        || reference.height <= 0.0
    {
        return None;
    }
    let win = Size::new(win_w as f32, win_h as f32);
    let max_fit = (win.width / reference.width).min(win.height / reference.height);
    let mut scale = fit_scale(win, reference, scaling);
    let mut desired_w = (reference.width * scale).round();
    let mut desired_h = (reference.height * scale).round();
    if matches!(scaling, Scaling::Integer)
        && (desired_w > win.width || desired_h > win.height || scale <= 0.0)
    {
        let min_scale = if fallback_min_scale.is_finite() && fallback_min_scale > 0.0 {
            fallback_min_scale
        } else {
            0.0
        };
        scale = fit_scale(win, reference, Scaling::Fit { min_scale });
    }
    // Cap uniform scale to what fits the window so independent clamping can
    // never distort aspect ratio when `min_scale` exceeds `max_fit`.
    if !matches!(scaling, Scaling::Integer) || desired_w > win.width || desired_h > win.height {
        scale = scale.min(max_fit);
        desired_w = (reference.width * scale).round();
        desired_h = (reference.height * scale).round();
    }
    let vp_w = if desired_w.is_finite() && desired_w >= 1.0 {
        (desired_w as u32).clamp(1, win_w)
    } else {
        1
    };
    let vp_h = if desired_h.is_finite() && desired_h >= 1.0 {
        (desired_h as u32).clamp(1, win_h)
    } else {
        1
    };
    Some(PixelRect {
        x: (win_w - vp_w) / 2,
        y: (win_h - vp_h) / 2,
        width: vp_w,
        height: vp_h,
    })
}

/// Computes initial windowed physical pixel dimensions as an integer multiple
/// of `reference`, clamping `scale` into `[min_scale, max_scale]` (order of
/// `min_scale`/`max_scale` is normalized if swapped).
#[must_use]
pub const fn window_pixels(
    reference: (u32, u32),
    scale: u8,
    min_scale: u8,
    max_scale: u8,
) -> (u32, u32) {
    let (lo, hi) = if min_scale <= max_scale {
        (min_scale, max_scale)
    } else {
        (max_scale, min_scale)
    };
    let clamped = if scale < lo {
        lo
    } else if scale > hi {
        hi
    } else {
        scale
    };
    let factor = clamped as u32;
    (
        reference.0.saturating_mul(factor),
        reference.1.saturating_mul(factor),
    )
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
