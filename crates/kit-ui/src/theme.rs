//! Data-driven UI theme tokens with strict `#RRGGBB`/`#RRGGBBAA` validation
//! and [`UiTrustZone`] isolation for trusted recovery/mod-manager overlays.

use kit_pack::source::RelPath;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::fmt;

/// Trust classification separating moddable game UI from protected engine
/// overlays (such as the recovery screen, mod manager, or fatal-error dialog).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum UiTrustZone {
    /// Normal gameplay HUD, title, dialog, and menu UI that packs may restyle.
    Moddable,
    /// Protected shell overlay that always uses built-in trusted styling and
    /// layout regardless of active mod overrides.
    TrustedOverlay,
}

/// Validated 8-bit sRGB color with alpha.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Rgba8 {
    /// Red channel (`0..=255`).
    pub r: u8,
    /// Green channel (`0..=255`).
    pub g: u8,
    /// Blue channel (`0..=255`).
    pub b: u8,
    /// Alpha channel (`0..=255`).
    pub a: u8,
}

impl Rgba8 {
    /// Constructs a color from channels.
    #[must_use]
    pub const fn new(r: u8, g: u8, b: u8, a: u8) -> Self {
        Self { r, g, b, a }
    }

    /// Parses strict `#RRGGBB` or `#RRGGBBAA` hex notation.
    ///
    /// # Errors
    ///
    /// Returns [`ThemeError::InvalidColor`] on malformed strings.
    pub fn parse_hex(raw: &str) -> Result<Self, ThemeError> {
        let Some(hex) = raw.strip_prefix('#') else {
            return Err(ThemeError::InvalidColor {
                raw: raw.to_owned(),
            });
        };
        if !hex.is_ascii() || (hex.len() != 6 && hex.len() != 8) {
            return Err(ThemeError::InvalidColor {
                raw: raw.to_owned(),
            });
        }
        let byte = |range: std::ops::Range<usize>| {
            u8::from_str_radix(&hex[range], 16).map_err(|_| ThemeError::InvalidColor {
                raw: raw.to_owned(),
            })
        };
        let r = byte(0..2)?;
        let g = byte(2..4)?;
        let b = byte(4..6)?;
        let a = if hex.len() == 8 { byte(6..8)? } else { 255 };
        Ok(Self { r, g, b, a })
    }

    /// Formats as lowercase `#rrggbbaa` (or `#rrggbb` when fully opaque).
    #[must_use]
    pub fn to_hex(self) -> String {
        if self.a == 255 {
            format!("#{:02x}{:02x}{:02x}", self.r, self.g, self.b)
        } else {
            format!("#{:02x}{:02x}{:02x}{:02x}", self.r, self.g, self.b, self.a)
        }
    }

    /// Converts to normalized `[r, g, b, a]` sRGB floats in `0.0..=1.0`.
    #[must_use]
    pub fn to_f32_array(self) -> [f32; 4] {
        [
            f32::from(self.r) / 255.0,
            f32::from(self.g) / 255.0,
            f32::from(self.b) / 255.0,
            f32::from(self.a) / 255.0,
        ]
    }
}

impl fmt::Display for Rgba8 {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.to_hex())
    }
}

impl Serialize for Rgba8 {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(&self.to_hex())
    }
}

impl<'de> Deserialize<'de> for Rgba8 {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let raw = String::deserialize(deserializer)?;
        Self::parse_hex(&raw).map_err(serde::de::Error::custom)
    }
}

/// Static validation limits for [`ThemeSpec`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ThemeLimits {
    /// Maximum color tokens.
    pub max_colors: usize,
    /// Maximum spacing tokens.
    pub max_spacing: usize,
    /// Maximum border tokens.
    pub max_borders: usize,
    /// Maximum font stem bindings.
    pub max_fonts: usize,
    /// Maximum byte length of any token key.
    pub max_key_bytes: usize,
    /// Maximum pixel/logical-unit value for spacing or border metrics.
    pub max_metric_px: u16,
}

impl Default for ThemeLimits {
    fn default() -> Self {
        Self {
            max_colors: 256,
            max_spacing: 128,
            max_borders: 64,
            max_fonts: 32,
            max_key_bytes: 64,
            max_metric_px: 1024,
        }
    }
}

/// Validation failure on a [`ThemeSpec`] or [`Rgba8`].
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum ThemeError {
    /// Hex color string was not `#RRGGBB` or `#RRGGBBAA`.
    InvalidColor {
        /// Offending input string.
        raw: String,
    },
    /// Token key was empty, overly long, or contained invalid characters.
    InvalidTokenKey {
        /// Offending key.
        key: String,
    },
    /// Font asset stem was not a valid pack-relative path.
    InvalidFontStem {
        /// Token key.
        key: String,
        /// Rejected stem.
        stem: String,
    },
    /// Token map exceeded configured count limit.
    LimitExceeded {
        /// Name of the exceeded limit.
        limit: &'static str,
        /// Observed count.
        found: usize,
        /// Allowed maximum.
        max: usize,
    },
    /// Spacing or border metric exceeded `ThemeLimits::max_metric_px`.
    MetricOutOfRange {
        /// Token key.
        key: String,
        /// Observed value.
        value: u16,
        /// Allowed maximum.
        max: u16,
    },
}

impl fmt::Display for ThemeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidColor { raw } => {
                write!(
                    f,
                    "invalid hex color `{raw}` (expected #RRGGBB or #RRGGBBAA)"
                )
            }
            Self::InvalidTokenKey { key } => write!(f, "invalid theme token key `{key}`"),
            Self::InvalidFontStem { key, stem } => {
                write!(
                    f,
                    "theme font `{key}` has invalid pack-relative stem `{stem}`"
                )
            }
            Self::LimitExceeded { limit, found, max } => {
                write!(f, "theme {limit} ({found}) exceeds maximum of {max}")
            }
            Self::MetricOutOfRange { key, value, max } => {
                write!(
                    f,
                    "theme metric `{key}` value {value} exceeds maximum of {max}"
                )
            }
        }
    }
}

impl std::error::Error for ThemeError {}

/// Declarative, patch-composable UI theme specification.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ThemeSpec {
    /// Named color tokens (e.g. `"panel.bg"`, `"text.primary"`, `"hp.fill"`).
    #[serde(default)]
    pub colors: BTreeMap<String, Rgba8>,
    /// Named spacing metrics in logical pixels.
    #[serde(default)]
    pub spacing: BTreeMap<String, u16>,
    /// Named border widths/radii in logical pixels.
    #[serde(default)]
    pub borders: BTreeMap<String, u16>,
    /// Named logical font asset stems (resolved via `kit_pack::Content::resolve_candidates`).
    #[serde(default)]
    pub fonts: BTreeMap<String, String>,
}

impl ThemeSpec {
    /// Validates every token key, count, metric bound, and font stem against `limits`.
    ///
    /// # Errors
    ///
    /// Returns every [`ThemeError`] encountered.
    pub fn validate(&self, limits: &ThemeLimits) -> Result<(), Vec<ThemeError>> {
        let mut errors = Vec::new();
        if self.colors.len() > limits.max_colors {
            errors.push(ThemeError::LimitExceeded {
                limit: "color count",
                found: self.colors.len(),
                max: limits.max_colors,
            });
        }
        if self.spacing.len() > limits.max_spacing {
            errors.push(ThemeError::LimitExceeded {
                limit: "spacing count",
                found: self.spacing.len(),
                max: limits.max_spacing,
            });
        }
        if self.borders.len() > limits.max_borders {
            errors.push(ThemeError::LimitExceeded {
                limit: "border count",
                found: self.borders.len(),
                max: limits.max_borders,
            });
        }
        if self.fonts.len() > limits.max_fonts {
            errors.push(ThemeError::LimitExceeded {
                limit: "font count",
                found: self.fonts.len(),
                max: limits.max_fonts,
            });
        }

        for key in self.colors.keys() {
            if !is_valid_token_key(key, limits.max_key_bytes) {
                errors.push(ThemeError::InvalidTokenKey { key: key.clone() });
            }
        }
        for (key, &val) in &self.spacing {
            if !is_valid_token_key(key, limits.max_key_bytes) {
                errors.push(ThemeError::InvalidTokenKey { key: key.clone() });
            }
            if val > limits.max_metric_px {
                errors.push(ThemeError::MetricOutOfRange {
                    key: key.clone(),
                    value: val,
                    max: limits.max_metric_px,
                });
            }
        }
        for (key, &val) in &self.borders {
            if !is_valid_token_key(key, limits.max_key_bytes) {
                errors.push(ThemeError::InvalidTokenKey { key: key.clone() });
            }
            if val > limits.max_metric_px {
                errors.push(ThemeError::MetricOutOfRange {
                    key: key.clone(),
                    value: val,
                    max: limits.max_metric_px,
                });
            }
        }
        for (key, stem) in &self.fonts {
            if !is_valid_token_key(key, limits.max_key_bytes) {
                errors.push(ThemeError::InvalidTokenKey { key: key.clone() });
            }
            if RelPath::parse(stem).is_err() {
                errors.push(ThemeError::InvalidFontStem {
                    key: key.clone(),
                    stem: stem.clone(),
                });
            }
        }

        if errors.is_empty() {
            Ok(())
        } else {
            Err(errors)
        }
    }

    /// Produces a new theme by layering `overlay` tokens over `self`.
    #[must_use]
    pub fn merged_with(&self, overlay: &Self) -> Self {
        let mut out = self.clone();
        for (k, &v) in &overlay.colors {
            out.colors.insert(k.clone(), v);
        }
        for (k, &v) in &overlay.spacing {
            out.spacing.insert(k.clone(), v);
        }
        for (k, &v) in &overlay.borders {
            out.borders.insert(k.clone(), v);
        }
        for (k, v) in &overlay.fonts {
            out.fonts.insert(k.clone(), v.clone());
        }
        out
    }

    /// Looks up a color token.
    #[must_use]
    pub fn color(&self, key: &str) -> Option<Rgba8> {
        self.colors.get(key).copied()
    }

    /// Looks up a spacing token.
    #[must_use]
    pub fn spacing(&self, key: &str) -> Option<u16> {
        self.spacing.get(key).copied()
    }

    /// Looks up a border metric token.
    #[must_use]
    pub fn border(&self, key: &str) -> Option<u16> {
        self.borders.get(key).copied()
    }

    /// Looks up a font asset stem token.
    #[must_use]
    pub fn font(&self, key: &str) -> Option<&str> {
        self.fonts.get(key).map(String::as_str)
    }
}

pub(crate) fn is_valid_token_key(key: &str, max_bytes: usize) -> bool {
    !key.is_empty()
        && key.len() <= max_bytes
        && key
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
}

/// Trust-zone-aware theme registry separating moddable game themes from the
/// immutable trusted overlay theme.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ThemeRegistry {
    trusted_overlay: ThemeSpec,
    default_moddable: ThemeSpec,
    active_moddable: ThemeSpec,
}

impl ThemeRegistry {
    /// Creates a registry with explicit immutable `trusted_overlay` and default
    /// `moddable` themes.
    #[must_use]
    pub fn new(trusted_overlay: ThemeSpec, default_moddable: ThemeSpec) -> Self {
        Self {
            trusted_overlay,
            active_moddable: default_moddable.clone(),
            default_moddable,
        }
    }

    /// Validates and applies a mod-supplied theme overlay to
    /// [`UiTrustZone::Moddable`] only. [`UiTrustZone::TrustedOverlay`] is never
    /// modified.
    ///
    /// # Errors
    ///
    /// Returns validation errors without altering the active theme if `overlay`
    /// or the resulting merged theme violates `limits`.
    pub fn apply_mod_overlay(
        &mut self,
        overlay: &ThemeSpec,
        limits: &ThemeLimits,
    ) -> Result<(), Vec<ThemeError>> {
        overlay.validate(limits)?;
        let merged = self.default_moddable.merged_with(overlay);
        merged.validate(limits)?;
        self.active_moddable = merged;
        Ok(())
    }

    /// Resets the moddable theme back to its built-in default.
    pub fn reset_mod_overlay(&mut self) {
        self.active_moddable = self.default_moddable.clone();
    }

    /// Returns the active [`ThemeSpec`] for `zone`.
    #[must_use]
    pub const fn theme_for(&self, zone: UiTrustZone) -> &ThemeSpec {
        match zone {
            UiTrustZone::Moddable => &self.active_moddable,
            UiTrustZone::TrustedOverlay => &self.trusted_overlay,
        }
    }
}
