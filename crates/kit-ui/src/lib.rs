//! Game-agnostic presentation modding seams and unified mod CLI reporting.
//!
//! `kit-ui` is pure Rust with zero engine/Bevy dependencies so simulation
//! cores, validators, headless CLI tools, and desktop renderers can share:
//!
//! - [`theme`]: validated `#RRGGBB`/`#RRGGBBAA` themes with explicit
//!   [`UiTrustZone::TrustedOverlay`] isolation so mods can never hide or
//!   corrupt recovery/mod-manager/error overlays.
//! - [`layout`]: bounded declarative UI screen trees with safe `{key}`
//!   template substitution and reserved trusted-screen protection.
//! - [`shader`]: static `.wgsl` shader-override validation (comment-aware,
//!   rejecting compute/storage escapes in fragment slots) with fail-closed
//!   fallback to built-in shaders and structured diagnostics.
//! - [`audio_cues`]: logical audio cue routing tables with volume/pitch bounds
//!   and priority-ordered [`kit_pack::Content::resolve_candidates`] lookup.
//! - [`cli`]: unified human-readable and JSON mod inspection, validation, and
//!   starter-pack scaffolding built on [`kit_pack::PackCatalog`].

pub mod audio_cues;
pub mod cli;
pub mod layout;
pub mod shader;
pub mod theme;

pub use audio_cues::{
    AudioBus, AudioCueError, AudioCueLimits, AudioCueSpec, AudioCueTable, ResolvedAudioCue,
};
pub use cli::{
    IgnoredPackSummary, InvalidPackSummary, ModInspectReport, ModPackSummary, ModValidateReport,
    ScaffoldOptions, inspect_catalog, scaffold_mod_dir, validate_catalog,
};
pub use kit_pack::manifest::PackId;
pub use layout::{
    UiLayoutError, UiLayoutLimits, UiNode, UiNodeKind, UiScreenSpec, UiStyle, render_template,
};
pub use shader::{
    ResolvedShader, ShaderDiagnostic, ShaderError, ShaderLimits, ShaderRegistry, ShaderSlotSpec,
    ShaderStage, validate_wgsl_source,
};
pub use theme::{Rgba8, ThemeError, ThemeLimits, ThemeRegistry, ThemeSpec, UiTrustZone};
