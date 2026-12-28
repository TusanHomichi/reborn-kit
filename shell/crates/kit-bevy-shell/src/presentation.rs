//! Bevy adapter resources for [`kit_ui`] themes, [`UiTrustZone`] isolation,
//! and validated `.wgsl` shader overrides with fail-closed fallback.

use bevy::color::Color;
use bevy::ecs::resource::Resource;
use kit_ui::{
    ResolvedShader, Rgba8, ShaderDiagnostic, ShaderError, ShaderLimits, ShaderRegistry,
    ShaderSlotSpec, ThemeError, ThemeLimits, ThemeRegistry, ThemeSpec, UiTrustZone,
};

/// Converts a validated [`Rgba8`] theme color into a Bevy sRGB [`Color`].
#[must_use]
pub fn rgba8_to_color(c: Rgba8) -> Color {
    let [r, g, b, a] = c.to_f32_array();
    Color::srgba(r, g, b, a)
}

/// Bevy [`Resource`] wrapping [`ThemeRegistry`] so game UI reads moddable
/// theme tokens while recovery/mod-manager overlays always read immutable
/// [`UiTrustZone::TrustedOverlay`] tokens and built-in engine font handles.
#[derive(Resource, Debug, Clone, PartialEq, Eq)]
pub struct ThemePalette {
    registry: ThemeRegistry,
}

impl ThemePalette {
    /// Creates a Bevy theme resource from immutable `trusted_overlay` and
    /// default `moddable` themes.
    #[must_use]
    pub fn new(trusted_overlay: ThemeSpec, default_moddable: ThemeSpec) -> Self {
        Self {
            registry: ThemeRegistry::new(trusted_overlay, default_moddable),
        }
    }

    /// Validates and applies a mod theme overlay to [`UiTrustZone::Moddable`]
    /// only; [`UiTrustZone::TrustedOverlay`] is untouched.
    pub fn apply_mod_overlay(
        &mut self,
        overlay: &ThemeSpec,
        limits: &ThemeLimits,
    ) -> Result<(), Vec<ThemeError>> {
        self.registry.apply_mod_overlay(overlay, limits)
    }

    /// Resets the moddable theme back to its built-in default.
    pub fn reset_mod_overlay(&mut self) {
        self.registry.reset_mod_overlay();
    }

    /// Resolves a theme color token as a Bevy [`Color`], returning `fallback`
    /// if the token is unset.
    #[must_use]
    pub fn color(&self, zone: UiTrustZone, token: &str, fallback: Color) -> Color {
        self.registry
            .theme_for(zone)
            .color(token)
            .map_or(fallback, rgba8_to_color)
    }

    /// Resolves a spacing token in logical pixels, returning `fallback` if unset.
    #[must_use]
    pub fn spacing(&self, zone: UiTrustZone, token: &str, fallback: f32) -> f32 {
        self.registry
            .theme_for(zone)
            .spacing(token)
            .map_or(fallback, f32::from)
    }

    /// Resolves a border metric token in logical pixels, returning `fallback` if unset.
    #[must_use]
    pub fn border(&self, zone: UiTrustZone, token: &str, fallback: f32) -> f32 {
        self.registry
            .theme_for(zone)
            .border(token)
            .map_or(fallback, f32::from)
    }

    /// Resolves a logical font asset stem for [`UiTrustZone::Moddable`] UI.
    ///
    /// Protected [`UiTrustZone::TrustedOverlay`] screens must always render
    /// with built-in engine font handles (such as `kit_bevy_shell::pixel_font`)
    /// and never resolve pack-supplied fonts.
    #[must_use]
    pub fn moddable_font_stem(&self, token: &str) -> Option<&str> {
        self.registry.theme_for(UiTrustZone::Moddable).font(token)
    }
}

/// Bevy [`Resource`] wrapping [`ShaderRegistry`] for validated pack `.wgsl`
/// overrides with fail-closed fallback to built-in shaders.
#[derive(Resource, Debug, Clone, Default)]
pub struct ShaderOverrides {
    registry: ShaderRegistry,
}

impl ShaderOverrides {
    /// Creates an empty shader overrides resource.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Registers a built-in shader slot.
    pub fn register_slot(&mut self, spec: ShaderSlotSpec) {
        self.registry.register_slot(spec);
    }

    /// Validates and applies a mod `.wgsl` override (falling back fail-closed
    /// to the slot's built-in shader on validation errors).
    pub fn apply_override(
        &mut self,
        slot_id: &str,
        owner: kit_ui::PackId,
        wgsl_source: String,
        limits: &ShaderLimits,
    ) -> Result<bool, ShaderError> {
        self.registry
            .apply_override(slot_id, owner, wgsl_source, limits)
    }

    /// Reverts an active override back to the built-in shader when backend
    /// GPU/Naga compilation fails, recording a [`ShaderDiagnostic`].
    pub fn mark_compile_failed(
        &mut self,
        slot_id: &str,
        reason: impl Into<String>,
    ) -> Result<bool, ShaderError> {
        self.registry.mark_compile_failed(slot_id, reason)
    }

    /// Resolves the active WGSL shader for `slot_id`.
    #[must_use]
    pub fn resolve(&self, slot_id: &str) -> Option<ResolvedShader<'_>> {
        self.registry.resolve(slot_id)
    }

    /// Returns fallback diagnostics recorded when mod shaders failed validation
    /// or backend compilation.
    #[must_use]
    pub fn diagnostics(&self) -> &[ShaderDiagnostic] {
        self.registry.diagnostics()
    }

    /// Direct access to the underlying [`ShaderRegistry`].
    #[must_use]
    pub const fn registry(&self) -> &ShaderRegistry {
        &self.registry
    }

    /// Mutable access to the underlying [`ShaderRegistry`].
    pub fn registry_mut(&mut self) -> &mut ShaderRegistry {
        &mut self.registry
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use kit_ui::{PackId, ShaderStage};

    #[test]
    fn theme_palette_keeps_trusted_overlay_immutable_under_mod_overrides() {
        let mut trusted = ThemeSpec::default();
        trusted
            .colors
            .insert("panel.bg".to_owned(), Rgba8::new(20, 24, 32, 255));
        trusted
            .fonts
            .insert("body".to_owned(), "fonts/should_be_cleared".to_owned());
        let mut default_game = ThemeSpec::default();
        default_game
            .colors
            .insert("panel.bg".to_owned(), Rgba8::new(0, 0, 128, 255));

        let mut palette = ThemePalette::new(trusted, default_game);
        let mut mod_override = ThemeSpec::default();
        mod_override
            .colors
            .insert("panel.bg".to_owned(), Rgba8::new(255, 0, 0, 255));
        mod_override
            .fonts
            .insert("body".to_owned(), "fonts/custom".to_owned());
        palette
            .apply_mod_overlay(&mod_override, &ThemeLimits::default())
            .unwrap();

        assert_eq!(
            palette.color(UiTrustZone::Moddable, "panel.bg", Color::BLACK),
            rgba8_to_color(Rgba8::new(255, 0, 0, 255))
        );
        assert_eq!(
            palette.color(UiTrustZone::TrustedOverlay, "panel.bg", Color::BLACK),
            rgba8_to_color(Rgba8::new(20, 24, 32, 255))
        );
        assert_eq!(palette.moddable_font_stem("body"), Some("fonts/custom"));
    }

    #[test]
    fn shader_overrides_resource_falls_back_on_invalid_wgsl_and_compile_failure() {
        let builtin = "@fragment fn fs_main() -> @location(0) vec4<f32> { return vec4<f32>(1.0); }";
        let valid_mod =
            "@fragment fn fs_main() -> @location(0) vec4<f32> { return vec4<f32>(0.2); }";
        let mut overrides = ShaderOverrides::new();
        overrides.register_slot(ShaderSlotSpec {
            slot_id: "post.crt".to_owned(),
            stage: ShaderStage::FragmentPostProcess,
            fragment_entry: "fs_main".to_owned(),
            vertex_entry: None,
            builtin_wgsl: builtin.to_owned(),
        });

        // 1. Valid override activates.
        assert!(
            overrides
                .apply_override(
                    "post.crt",
                    PackId::new("good-mod").unwrap(),
                    valid_mod.to_owned(),
                    &ShaderLimits::default(),
                )
                .unwrap()
        );
        let active = overrides.resolve("post.crt").unwrap();
        assert_eq!(active.wgsl, valid_mod);
        assert_eq!(active.owner.map(PackId::as_str), Some("good-mod"));
        assert!(!active.used_fallback);

        // 2. Rejected replacement reverts fail-closed to built-in and records diagnostic.
        assert!(
            !overrides
                .apply_override(
                    "post.crt",
                    PackId::new("bad-mod").unwrap(),
                    "@compute fn cs() {} @fragment fn fs_main() {}".to_owned(),
                    &ShaderLimits::default(),
                )
                .unwrap()
        );
        let reverted = overrides.resolve("post.crt").unwrap();
        assert_eq!(reverted.wgsl, builtin);
        assert!(reverted.owner.is_none());
        assert!(reverted.used_fallback);
        assert_eq!(overrides.diagnostics().len(), 1);
        assert_eq!(overrides.diagnostics()[0].owner.as_str(), "bad-mod");

        // 3. Backend compile failure on a statically accepted override also falls back fail-closed.
        assert!(
            overrides
                .apply_override(
                    "post.crt",
                    PackId::new("type-err-mod").unwrap(),
                    valid_mod.to_owned(),
                    &ShaderLimits::default(),
                )
                .unwrap()
        );
        assert!(
            overrides
                .mark_compile_failed("post.crt", "type mismatch in return expression")
                .unwrap()
        );
        let after_compile_err = overrides.resolve("post.crt").unwrap();
        assert_eq!(after_compile_err.wgsl, builtin);
        assert!(after_compile_err.owner.is_none());
        assert!(after_compile_err.used_fallback);
        assert_eq!(overrides.diagnostics().len(), 2);
        assert_eq!(overrides.diagnostics()[1].owner.as_str(), "type-err-mod");
        assert!(matches!(
            overrides.diagnostics()[1].errors.as_slice(),
            [ShaderError::CompileFailed { .. }]
        ));
    }
}
