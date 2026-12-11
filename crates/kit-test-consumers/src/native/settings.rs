//! Native settings: v1 (`version`, written by a lenient reader, with a
//! `load_list` list whose first entry is the root) and the unified v2.

use kit_diag::{DecodeMode, JsonPointer};
use kit_pack::manifest::{PackId, PackKind};
use kit_pack::resolver::ModEntry;
use kit_settings::{Chain, GameSettings, MigrationContext, MigrationError, ModSettings, Settings};
use serde::{Deserialize, Serialize};

/// Display options.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct Graphics {
    /// Fullscreen.
    pub fullscreen: bool,
    /// Aspect mode name.
    pub aspect: String,
}

/// Sound options.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct Audio {
    /// Master volume in percent.
    pub volume: u8,
}

impl Default for Audio {
    fn default() -> Self {
        Self { volume: 80 }
    }
}

/// The game's block of the unified file.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct NativeSettings {
    /// Display.
    pub graphics: Graphics,
    /// Sound.
    pub audio: Audio,
}

fn default_load_list() -> Vec<String> {
    vec!["sandbox".to_owned()]
}

/// Layout v1 (decoded leniently: its writer ignored unknown keys).
#[derive(Debug, Clone, Deserialize)]
pub struct V1 {
    /// Always 1 when present.
    #[serde(default)]
    pub version: u32,
    /// Display.
    #[serde(default)]
    pub graphics: Graphics,
    /// Sound.
    #[serde(default)]
    pub audio: Audio,
    /// Root first, then enabled overlays, by id or folder path.
    #[serde(default = "default_load_list")]
    pub load_list: Vec<String>,
}

fn invalid(index: usize, reason: &'static str) -> MigrationError {
    MigrationError::Invalid {
        pointer: JsonPointer::from_tokens(["load_list", &index.to_string()]),
        reason,
    }
}

/// Converts a v1 `load_list` into a root and explicit entries: listed
/// overlays enabled in order, every other discovered overlay disabled (so
/// the upgrade switches nothing on).
///
/// # Errors
///
/// An entry naming no discovered pack, a repeat, or a root out of place.
pub fn load_list(order: &[String], cx: &MigrationContext) -> Result<ModSettings, MigrationError> {
    let mut root = None;
    let mut entries: Vec<ModEntry> = Vec::new();
    for (i, raw) in order.iter().enumerate() {
        let pack = cx
            .find(raw)
            .ok_or_else(|| invalid(i, "names no discovered pack"))?;
        if root.as_ref() == Some(&pack.id) || entries.iter().any(|e| e.id == pack.id) {
            return Err(invalid(i, "repeats a pack"));
        }
        match (i, pack.kind) {
            (0, PackKind::Base | PackKind::Sandbox) => root = Some(pack.id.clone()),
            (0, PackKind::Overlay) => return Err(invalid(i, "the first pack must be a root")),
            (0, PackKind::TotalConversion) | (_, PackKind::Overlay) => {
                entries.push(ModEntry {
                    id: pack.id.clone(),
                    enabled: true,
                });
            }
            _ => return Err(invalid(i, "only the first pack may be a root")),
        }
    }
    let mut rest: Vec<&PackId> = cx
        .packs
        .iter()
        .filter(|p| matches!(p.kind, PackKind::Overlay | PackKind::TotalConversion))
        .map(|p| &p.id)
        .filter(|id| !entries.iter().any(|e| e.id == **id))
        .collect();
    rest.sort();
    entries.extend(rest.into_iter().map(|id| ModEntry {
        id: id.clone(),
        enabled: false,
    }));
    Ok(ModSettings { root, entries })
}

fn v1_to_unified(
    v1: V1,
    cx: &MigrationContext,
) -> Result<Settings<NativeSettings>, MigrationError> {
    let mods = load_list(&v1.load_list, cx)?;
    Ok(Settings::new(
        mods,
        NativeSettings {
            graphics: v1.graphics,
            audio: v1.audio,
        },
    ))
}

impl GameSettings for NativeSettings {
    const LEGACY_VERSION_KEY: Option<&'static str> = Some("version");
    const MISSING_VERSION: Option<u32> = Some(1);

    fn migrations() -> Chain<Settings<Self>> {
        Chain::<V1>::start(1, DecodeMode::Lenient)
            .then::<Settings<Self>>(DecodeMode::Strict, v1_to_unified)
    }
}
