//! Cartridge settings: v1 (fewer options), v2 (more options, the old
//! enabled/disabled/load-order mod lists) and the unified v3. The v2 writer
//! filled every field from defaults, so a v2 file may carry no version at
//! all; a file without one is read as v2.

use kit_diag::{DecodeMode, JsonPointer};
use kit_pack::manifest::{PackId, PackKind};
use kit_pack::resolver::ModEntry;
use kit_settings::{Chain, GameSettings, MigrationContext, MigrationError, ModSettings, Settings};
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;

/// Display options.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct Graphics {
    /// Aspect mode name.
    pub aspect: String,
    /// Integer window scale.
    pub scale: u8,
    /// Interface scale in percent (added in v2).
    pub ui_percent: u8,
}

impl Default for Graphics {
    fn default() -> Self {
        Self {
            aspect: "original".into(),
            scale: 3,
            ui_percent: 100,
        }
    }
}

/// Sound options.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct Audio {
    /// Master volume in percent.
    pub volume_pct: u8,
    /// Muted.
    pub muted: bool,
    /// Mute while the window is unfocused (added in v2).
    pub quiet_in_background: bool,
}

impl Default for Audio {
    fn default() -> Self {
        Self {
            volume_pct: 80,
            muted: false,
            quiet_in_background: false,
        }
    }
}

/// The game's block of the unified file.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct CartridgeSettings {
    /// Display.
    pub graphics: Graphics,
    /// Sound.
    pub audio: Audio,
}

/// v1 display options.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct GraphicsV1 {
    /// Aspect mode name.
    pub aspect: String,
    /// Integer window scale.
    pub scale: u8,
}

impl Default for GraphicsV1 {
    fn default() -> Self {
        let g = Graphics::default();
        Self {
            aspect: g.aspect,
            scale: g.scale,
        }
    }
}

/// v1 sound options.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct AudioV1 {
    /// Master volume in percent.
    pub volume_pct: u8,
    /// Muted.
    pub muted: bool,
}

impl Default for AudioV1 {
    fn default() -> Self {
        Self {
            volume_pct: Audio::default().volume_pct,
            muted: false,
        }
    }
}

/// The v1/v2 mod lists.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct LegacyMods {
    /// Explicitly enabled ids.
    pub enabled: Vec<String>,
    /// Explicitly disabled ids.
    pub disabled: Vec<String>,
    /// Player load order.
    pub load_order: Vec<String>,
}

/// Layout v1.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct V1 {
    /// Always 1.
    pub format_version: u32,
    /// Display.
    #[serde(default)]
    pub graphics: GraphicsV1,
    /// Sound.
    #[serde(default)]
    pub audio: AudioV1,
    /// Mods.
    #[serde(default)]
    pub mods: LegacyMods,
}

/// Layout v2.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct V2 {
    /// 2, or absent.
    #[serde(default)]
    pub format_version: u32,
    /// Display.
    #[serde(default)]
    pub graphics: Graphics,
    /// Sound.
    #[serde(default)]
    pub audio: Audio,
    /// Mods.
    #[serde(default)]
    pub mods: LegacyMods,
}

#[allow(
    clippy::unnecessary_wraps,
    reason = "every chain step may fail; this one cannot"
)]
fn v1_to_v2(v1: V1, _: &MigrationContext) -> Result<V2, MigrationError> {
    Ok(V2 {
        format_version: 2,
        graphics: Graphics {
            aspect: v1.graphics.aspect,
            scale: v1.graphics.scale,
            ..Graphics::default()
        },
        audio: Audio {
            volume_pct: v1.audio.volume_pct,
            muted: v1.audio.muted,
            ..Audio::default()
        },
        mods: v1.mods,
    })
}

fn dedup(list: &[String]) -> Vec<&str> {
    let mut seen = BTreeSet::new();
    list.iter()
        .map(|s| s.trim())
        .filter(|s| !s.is_empty() && seen.insert(*s))
        .collect()
}

fn pack_id(raw: &str, list: &str, index: usize) -> Result<PackId, MigrationError> {
    PackId::new(raw).map_err(|_| MigrationError::Invalid {
        pointer: JsonPointer::from_tokens(["mods", list, &index.to_string()]),
        reason: "not a valid pack id",
    })
}

/// Converts the legacy lists into explicit entries: the legacy load order
/// first, then every other known or named pack by id, each enabled unless
/// disabled (packs the legacy file never named keep their legacy default).
///
/// # Errors
///
/// An id that is both enabled and disabled, or not a valid pack id.
pub fn legacy_mods(
    mods: &LegacyMods,
    cx: &MigrationContext,
) -> Result<ModSettings, MigrationError> {
    let enabled = dedup(&mods.enabled);
    let disabled = dedup(&mods.disabled);
    if let Some(index) = disabled.iter().position(|id| enabled.contains(id)) {
        return Err(MigrationError::Invalid {
            pointer: JsonPointer::from_tokens(["mods", "disabled", &index.to_string()]),
            reason: "id is both enabled and disabled",
        });
    }
    let active = |id: &str| {
        !disabled.contains(&id)
            && (enabled.contains(&id) || cx.find(id).is_none_or(|p| p.enabled_by_default))
    };
    let mut entries: Vec<ModEntry> = Vec::new();
    let mut push = |id: PackId| {
        if !entries.iter().any(|e| e.id == id) {
            entries.push(ModEntry {
                enabled: active(id.as_str()),
                id,
            });
        }
    };
    for (i, raw) in dedup(&mods.load_order).into_iter().enumerate() {
        push(pack_id(raw, "load_order", i)?);
    }
    let mut rest: Vec<PackId> = cx
        .packs
        .iter()
        .filter(|p| matches!(p.kind, PackKind::Overlay | PackKind::TotalConversion))
        .map(|p| p.id.clone())
        .collect();
    for (list, ids) in [("enabled", &enabled), ("disabled", &disabled)] {
        for (i, raw) in ids.iter().enumerate() {
            rest.push(pack_id(raw, list, i)?);
        }
    }
    rest.sort();
    rest.into_iter().for_each(push);
    Ok(ModSettings {
        root: None,
        entries,
    })
}

fn v2_to_unified(
    v2: V2,
    cx: &MigrationContext,
) -> Result<Settings<CartridgeSettings>, MigrationError> {
    let mods = legacy_mods(&v2.mods, cx)?;
    Ok(Settings::new(
        mods,
        CartridgeSettings {
            graphics: v2.graphics,
            audio: v2.audio,
        },
    ))
}

impl GameSettings for CartridgeSettings {
    const MISSING_VERSION: Option<u32> = Some(2);

    fn migrations() -> Chain<Settings<Self>> {
        Chain::<V1>::start(1, DecodeMode::Strict)
            .then::<V2>(DecodeMode::Strict, v1_to_v2)
            .then::<Settings<Self>>(DecodeMode::Strict, v2_to_unified)
    }
}
