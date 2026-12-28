//! One versioned `settings.json` for every game on the kit, with typed
//! migration from each game's legacy layouts and fail-closed persistence.
//!
//! ```json
//! { "format_version": 3,
//!   "mods": { "root": null, "entries": [ { "id": "a", "enabled": true } ] },
//!   "game": { "volume": 80 } }
//! ```
//!
//! - [`load`] decides, without writing, whether the file is used, migrated,
//!   moved aside as damaged, or left untouched with saving locked (the
//!   decision table is on [`load`]).
//! - [`Store`] / [`SettingsStore`] hold the session's settings; only a
//!   [`Writable`] store can save, checked at compile time.
//! - [`Chain`] builds a game's migrations one typed step at a time.
//! - [`settings_schema`] is the file's Draft 2020-12 JSON Schema at the
//!   current version, for editors.

mod file;
mod load;
pub mod migrate;
mod store;

pub use file::{SaveError, SaveWarning, SettingsFile};
pub use load::{Damage, Loaded, LockReason, Notice, Persistence, load};
pub use migrate::{
    Chain, KnownPack, MigrationContext, MigrationError, MigrationInput, MigrationScan, RunError,
};
pub use store::{Locked, SaveOutcome, SettingsStore, Store, Writable, emit_load_notice};

use kit_pack::manifest::PackId;
use kit_pack::resolver::ModEntry;
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};

/// Settings file name.
pub const SETTINGS_FILE: &str = "settings.json";

/// Version key of the unified layout.
pub const VERSION_KEY: &str = "format_version";

/// The mod list every game shares.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ModSettings {
    /// Root override; `None` uses the game's default root.
    #[serde(default)]
    pub root: Option<PackId>,
    /// The player's entries, in load order.
    #[serde(default)]
    pub entries: Vec<ModEntry>,
}

/// A game's own settings block and its migration history.
pub trait GameSettings: Serialize + DeserializeOwned + Default + Clone + 'static {
    /// Key holding the version in legacy files that did not use
    /// [`VERSION_KEY`] (checked only when that key is absent).
    const LEGACY_VERSION_KEY: Option<&'static str> = None;
    /// Version assumed when a file names none (`None`: such a file is
    /// damaged).
    const MISSING_VERSION: Option<u32> = None;

    /// Games whose initial mod list depends on discovery can build it here.
    /// Called only when loading falls back to defaults. A partial scan then
    /// supplies a session-only list, even if it found no packs. Leave this
    /// unset for games whose defaults are independent of installed packs.
    const INITIAL_MODS: Option<fn(&MigrationContext) -> ModSettings> = None;

    /// Every supported layout, oldest first, ending at the unified one.
    fn migrations() -> Chain<Settings<Self>>;

    /// The Draft 2020-12 schema of the `game` block, embedded by
    /// [`settings_schema`]. The default accepts any value; [`load`] is the
    /// authority either way.
    #[must_use]
    fn schema() -> serde_json::Value {
        serde_json::json!({})
    }
}

/// Builds a Draft 2020-12 JSON Schema for a [`GameSettings`] block `T` with
/// subschemas inlined where possible, top-level `$schema` stripped, and any
/// remaining local JSON Pointer `$ref`s (such as `"#"` or `"#/$defs/…"` from
/// recursive types) rebased under `"#/properties/game"` so the result embeds
/// cleanly inside [`settings_schema`].
#[cfg(feature = "schema")]
#[must_use]
pub fn inline_game_schema<T: schemars::JsonSchema>() -> serde_json::Value {
    fn rebase_schema(value: &mut serde_json::Value) {
        let Some(map) = value.as_object_mut() else {
            return;
        };
        if let Some(serde_json::Value::String(r)) = map.get_mut("$ref") {
            if r == "#" {
                *r = "#/properties/game".to_owned();
            } else if let Some(rest) = r.strip_prefix("#/") {
                *r = format!("#/properties/game/{rest}");
            }
        }
        // Traverse only schema-bearing Draft 2020-12 keywords so literal
        // values inside `const`, `enum`, `default`, and `examples` are never
        // rewritten.
        for key in [
            "additionalProperties",
            "unevaluatedProperties",
            "items",
            "contains",
            "unevaluatedItems",
            "not",
            "if",
            "then",
            "else",
            "propertyNames",
            "contentSchema",
        ] {
            if let Some(sub) = map.get_mut(key) {
                rebase_schema(sub);
            }
        }
        for key in ["allOf", "anyOf", "oneOf", "prefixItems"] {
            if let Some(serde_json::Value::Array(items)) = map.get_mut(key) {
                for sub in items {
                    rebase_schema(sub);
                }
            }
        }
        for key in [
            "$defs",
            "definitions",
            "properties",
            "patternProperties",
            "dependentSchemas",
        ] {
            if let Some(serde_json::Value::Object(entries)) = map.get_mut(key) {
                for sub in entries.values_mut() {
                    rebase_schema(sub);
                }
            }
        }
    }

    let mut schema = schemars::generate::SchemaSettings::draft2020_12()
        .with(|s| s.inline_subschemas = true)
        .into_generator()
        .into_root_schema_for::<T>()
        .to_value();
    if let Some(obj) = schema.as_object_mut() {
        obj.remove("$schema");
    }
    rebase_schema(&mut schema);
    schema
}

/// The unified file at the current version of `G`'s chain: the mod list
/// with the kit's id rules, and the game block as [`GameSettings::schema`]
/// describes it.
#[must_use]
pub fn settings_schema<G: GameSettings>() -> serde_json::Value {
    use kit_pack::schema::{DRAFT_2020_12, mod_entry_schema, pack_id_schema};
    use serde_json::json;
    json!({
        "$schema": DRAFT_2020_12,
        "type": "object",
        "properties": {
            VERSION_KEY: {"const": G::migrations().current()},
            "mods": {
                "type": "object",
                "properties": {
                    "root": {"anyOf": [{"type": "null"}, pack_id_schema()]},
                    "entries": {"type": "array", "items": mod_entry_schema()},
                },
                "additionalProperties": false,
            },
            "game": G::schema(),
        },
        "required": [VERSION_KEY],
        "additionalProperties": false,
    })
}

/// The unified file.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Settings<G> {
    format_version: u32,
    /// The mod list.
    #[serde(default)]
    pub mods: ModSettings,
    /// The game's block.
    #[serde(default)]
    pub game: G,
}

impl<G: GameSettings> Settings<G> {
    /// Settings at the current version.
    #[must_use]
    pub fn new(mods: ModSettings, game: G) -> Self {
        Self {
            format_version: G::migrations().current(),
            mods,
            game,
        }
    }

    /// Version this value was decoded at (current unless read from a newer
    /// file).
    #[must_use]
    pub const fn format_version(&self) -> u32 {
        self.format_version
    }

    /// The same settings stamped with the current version.
    #[must_use]
    pub(crate) fn at_current(&self) -> Self {
        Self {
            format_version: G::migrations().current(),
            ..self.clone()
        }
    }
}

impl<G: GameSettings> Default for Settings<G> {
    fn default() -> Self {
        Self::new(ModSettings::default(), G::default())
    }
}
