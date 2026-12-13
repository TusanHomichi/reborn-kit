//! Native settings: v1 (`version`, written by a lenient reader, with a
//! `load_list` list whose first entry is the root) and the unified v2.

use kit_diag::{DecodeMode, JsonPointer};
use kit_pack::discovery::ScanPath;
use kit_pack::manifest::{PackId, PackKind};
use kit_pack::resolver::ModEntry;
use kit_settings::{Chain, GameSettings, MigrationContext, MigrationError, ModSettings, Settings};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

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
    /// Packs kept outside `mods/`, by path, relative ones from the game's
    /// folder (absent in files written before it existed, which read as
    /// none).
    pub extra_packs: Vec<PathBuf>,
}

impl NativeSettings {
    /// Every place the game in `game_dir` looks for packs: its `mods/`,
    /// then each extra pack.
    #[must_use]
    pub fn scan_paths(&self, game_dir: &Path) -> Vec<ScanPath> {
        std::iter::once(ScanPath::Folder(game_dir.join("mods")))
            .chain(
                self.extra_packs
                    .iter()
                    .map(|p| ScanPath::Pack(game_dir.join(p))),
            )
            .collect()
    }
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

/// A v1 `load_list`, migrated.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LoadList {
    /// The root and the entries.
    pub mods: ModSettings,
    /// Listed paths no discovered pack has, kept as places to scan.
    pub extra_packs: Vec<PathBuf>,
}

/// Converts a v1 `load_list` into a root and explicit entries: listed
/// overlays enabled in order, every other discovered overlay disabled (so
/// the upgrade switches nothing on). A listed name no discovered pack has
/// is kept, never guessed at or dropped: an id as the root (first) or an
/// enabled entry, for the resolver to report (`UnknownRoot`, a stale
/// entry) or to match once the pack is back. An overlay path becomes
/// an extra place to scan. A missing root path has no ID the resolver can
/// use, so it blocks the upgrade until that directory is identified.
///
/// # Errors
///
/// A blank name, a repeat, a discovered root out of place or a root
/// directory that discovery has yet to identify.
pub fn load_list(order: &[String], cx: &MigrationContext) -> Result<LoadList, MigrationError> {
    let mut root = None;
    let mut entries: Vec<ModEntry> = Vec::new();
    let mut extra_packs: Vec<PathBuf> = Vec::new();
    for (i, raw) in order.iter().enumerate() {
        if raw.trim().is_empty() {
            return Err(invalid(i, "is blank"));
        }
        let Some(pack) = cx.find(raw) else {
            let repeated = match PackId::new(raw) {
                Ok(id) if root.as_ref() == Some(&id) || entries.iter().any(|e| e.id == id) => true,
                Ok(id) if i == 0 => {
                    root = Some(id);
                    false
                }
                Ok(id) => {
                    entries.push(ModEntry { id, enabled: true });
                    false
                }
                Err(_) if i == 0 => {
                    return Err(MigrationError::UnresolvedPack {
                        pointer: JsonPointer::from_tokens(["load_list", "0"]),
                    });
                }
                Err(_) if extra_packs.iter().any(|p| p.as_os_str() == raw.as_str()) => true,
                Err(_) => {
                    extra_packs.push(PathBuf::from(raw));
                    false
                }
            };
            if repeated {
                return Err(invalid(i, "repeats a pack"));
            }
            continue;
        };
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
    Ok(LoadList {
        mods: ModSettings { root, entries },
        extra_packs,
    })
}

fn v1_to_unified(
    v1: V1,
    cx: &MigrationContext,
) -> Result<Settings<NativeSettings>, MigrationError> {
    let list = load_list(&v1.load_list, cx)?;
    Ok(Settings::new(
        list.mods,
        NativeSettings {
            graphics: v1.graphics,
            audio: v1.audio,
            extra_packs: list.extra_packs,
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
