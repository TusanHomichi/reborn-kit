//! Window construction, live fullscreen/VSync application, and clean-exit
//! keyboard shortcuts shared by desktop Bevy shells.

use bevy::input::ButtonInput;
use bevy::prelude::KeyCode;
use bevy::window::{
    MonitorSelection, PresentMode, Window, WindowMode, WindowPosition, WindowResizeConstraints,
    WindowResolution,
};

/// Game-agnostic primary window configuration.
#[derive(Debug, Clone, PartialEq)]
pub struct WindowSpec {
    /// Window title bar text.
    pub title: String,
    /// Initial windowed `(width, height)` passed to [`WindowResolution::new`]
    /// (logical pixels on DPI-scaled displays unless
    /// [`Self::scale_factor_override`] is set).
    pub resolution: (u32, u32),
    /// Optional explicit scale factor override passed to
    /// [`WindowResolution::with_scale_factor_override`]. Set `Some(1.0)` when
    /// requesting exact unscaled physical pixels on HiDPI displays.
    pub scale_factor_override: Option<f32>,
    /// Borderless fullscreen when `true`, windowed when `false`.
    pub fullscreen: bool,
    /// `PresentMode::AutoVsync` when `true`, `PresentMode::AutoNoVsync` when `false`.
    pub vsync: bool,
    /// Monitor targeted by borderless fullscreen and optional centering.
    pub monitor: MonitorSelection,
    /// Center on [`Self::monitor`] when windowed (useful when a specific
    /// monitor index is chosen).
    pub center_on_monitor: bool,
    /// Whether the player can resize the window.
    pub resizable: bool,
    /// Optional minimum logical window dimensions `(width, height)`.
    pub min_size: Option<(u32, u32)>,
}

impl WindowSpec {
    /// Creates a windowed, VSync-enabled, resizable window spec on the current
    /// monitor with no minimum size constraint or scale-factor override.
    #[must_use]
    pub fn new(title: impl Into<String>, resolution: (u32, u32)) -> Self {
        Self {
            title: title.into(),
            resolution,
            scale_factor_override: None,
            fullscreen: false,
            vsync: true,
            monitor: MonitorSelection::Current,
            center_on_monitor: false,
            resizable: true,
            min_size: None,
        }
    }

    /// Returns the Bevy [`WindowMode`] corresponding to [`Self::fullscreen`]
    /// and [`Self::monitor`].
    #[must_use]
    pub const fn window_mode(&self) -> WindowMode {
        if self.fullscreen {
            WindowMode::BorderlessFullscreen(self.monitor)
        } else {
            WindowMode::Windowed
        }
    }

    /// Returns the Bevy [`PresentMode`] corresponding to [`Self::vsync`].
    #[must_use]
    pub const fn present_mode(&self) -> PresentMode {
        if self.vsync {
            PresentMode::AutoVsync
        } else {
            PresentMode::AutoNoVsync
        }
    }

    /// Builds a Bevy [`Window`] from this specification.
    #[must_use]
    pub fn to_bevy_window(&self) -> Window {
        let position = if !self.fullscreen && self.center_on_monitor {
            WindowPosition::Centered(self.monitor)
        } else {
            WindowPosition::Automatic
        };
        let resize_constraints = match self.min_size {
            Some((w, h)) => WindowResizeConstraints {
                min_width: w as f32,
                min_height: h as f32,
                ..Default::default()
            },
            None => WindowResizeConstraints::default(),
        };
        let mut resolution =
            WindowResolution::new(self.resolution.0.max(1), self.resolution.1.max(1));
        if let Some(sf) = self
            .scale_factor_override
            .filter(|s| s.is_finite() && *s > 0.0)
        {
            resolution = resolution.with_scale_factor_override(sf);
        }
        Window {
            title: self.title.clone(),
            mode: self.window_mode(),
            position,
            resolution,
            present_mode: self.present_mode(),
            resizable: self.resizable,
            resize_constraints,
            ..Default::default()
        }
    }

    /// Applies live-mutable fields (`mode` and `present_mode`) to an existing
    /// Bevy [`Window`] only when they changed.
    pub fn apply_live(&self, window: &mut Window) {
        let mode = self.window_mode();
        if window.mode != mode {
            window.mode = mode;
        }
        let present = self.present_mode();
        if window.present_mode != present {
            window.present_mode = present;
        }
    }
}

/// Returns `true` when an explicit clean-exit keyboard shortcut (`Ctrl+Q` or
/// `Alt+F4`) was just pressed. Bare `Escape` is intentionally not matched so
/// games can bind it to cancel/pause.
#[must_use]
pub fn quit_shortcut_pressed(keys: &ButtonInput<KeyCode>) -> bool {
    let ctrl = keys.pressed(KeyCode::ControlLeft) || keys.pressed(KeyCode::ControlRight);
    let alt = keys.pressed(KeyCode::AltLeft) || keys.pressed(KeyCode::AltRight);
    (ctrl && keys.just_pressed(KeyCode::KeyQ)) || (alt && keys.just_pressed(KeyCode::F4))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn window_spec_builds_and_applies_live_mode_and_vsync() {
        let mut spec = WindowSpec::new("Demo", (960, 672));
        spec.monitor = MonitorSelection::Index(1);
        spec.center_on_monitor = true;
        spec.min_size = Some((320, 224));

        let mut win = spec.to_bevy_window();
        assert_eq!(win.title, "Demo");
        assert_eq!(win.mode, WindowMode::Windowed);
        assert_eq!(win.present_mode, PresentMode::AutoVsync);
        assert_eq!(win.resolution.scale_factor_override(), None);
        assert_eq!(
            win.position,
            WindowPosition::Centered(MonitorSelection::Index(1))
        );
        assert_eq!(win.resize_constraints.min_width, 320.0);
        assert_eq!(win.resize_constraints.min_height, 224.0);

        spec.scale_factor_override = Some(1.0);
        assert_eq!(
            spec.to_bevy_window().resolution.scale_factor_override(),
            Some(1.0)
        );
        spec.scale_factor_override = Some(0.0);
        assert_eq!(
            spec.to_bevy_window().resolution.scale_factor_override(),
            None
        );
        spec.scale_factor_override = Some(f32::NAN);
        assert_eq!(
            spec.to_bevy_window().resolution.scale_factor_override(),
            None
        );

        spec.fullscreen = true;
        spec.vsync = false;
        spec.apply_live(&mut win);
        assert_eq!(
            win.mode,
            WindowMode::BorderlessFullscreen(MonitorSelection::Index(1))
        );
        assert_eq!(win.present_mode, PresentMode::AutoNoVsync);
    }

    #[test]
    fn quit_shortcut_detects_ctrl_q_and_alt_f4_only() {
        let mut keys = ButtonInput::<KeyCode>::default();
        assert!(!quit_shortcut_pressed(&keys));

        keys.press(KeyCode::Escape);
        assert!(!quit_shortcut_pressed(&keys));

        keys.clear();
        keys.press(KeyCode::ControlLeft);
        keys.press(KeyCode::KeyQ);
        assert!(quit_shortcut_pressed(&keys));

        keys.clear_just_pressed(KeyCode::KeyQ);
        assert!(!quit_shortcut_pressed(&keys));

        keys.clear();
        keys.press(KeyCode::AltRight);
        keys.press(KeyCode::F4);
        assert!(quit_shortcut_pressed(&keys));
    }
}
