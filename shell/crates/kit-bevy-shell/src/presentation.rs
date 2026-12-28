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
/// [`UiTrustZone::TrustedOverlay`] tokens.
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

    /// Resolves a logical font asset stem for `zone`.
    #[must_use]
    pub fn font_stem(&self, zone: UiTrustZone, token: &str) -> Option<&str> {
        self.registry.theme_for(zone).font(token)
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

    /// Resolves the active WGSL shader for `slot_id`.
    #[must_use]
    pub fn resolve(&self, slot_id: &str) -> Option<ResolvedShader<'_>> {
        self.registry.resolve(slot_id)
    }

    /// Returns fallback diagnostics recorded when mod shaders failed validation.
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
    use kit_ui::ShaderStage;

    #[test]
    fn theme_palette_keeps_trusted_overlay_immutable_under_mod_overrides() {
        let mut trusted = ThemeSpec::default();
        trusted
            .colors
            .insert("panel.bg".to_owned(), Rgba8::new(20, 24, 32, 255));
        let mut default_game = ThemeSpec::default();
        default_game
            .colors
            .insert("panel.bg".to_owned(), Rgba8::new(0, 0, 128, 255));

        let mut palette = ThemePalette::new(trusted, default_game);
        let mut mod_override = ThemeSpec::default();
        mod_override
            .colors
            .insert("panel.bg".to_owned(), Rgba8::new(255, 0, 0, 255));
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
    }

    #[test]
    fn shader_overrides_resource_falls_back_on_invalid_wgsl() {
        let builtin = "@fragment fn fs_main() -> @location(0) vec4<f32> { return vec4<f32>(1.0); }";
        let mut overrides = ShaderOverrides::new();
        overrides.register_slot(ShaderSlotSpec {
            slot_id: "post.crt".to_owned(),
            stage: ShaderStage::FragmentPostProcess,
            fragment_entry: "fs_main".to_owned(),
            vertex_entry: None,
            builtin_wgsl: builtin.to_owned(),
        });
        assert_eq!(overrides.resolve("post.crt").unwrap().wgsl, builtin);
        assert!(overrides.diagnostics().is_empty());
    }
}
