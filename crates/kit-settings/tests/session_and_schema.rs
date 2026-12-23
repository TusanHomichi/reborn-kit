//! Tests for `Store::in_memory`, `Store::lock`, and `inline_game_schema`.

use kit_diag::DecodeMode;
use kit_settings::{
    Chain, GameSettings, LockReason, MigrationContext, SaveOutcome, Settings, Store,
};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
struct DemoSettings {
    #[serde(default)]
    volume: u8,
}

impl GameSettings for DemoSettings {
    fn migrations() -> Chain<Settings<Self>> {
        Chain::start(1, DecodeMode::Strict)
    }
}

#[test]
fn in_memory_store_never_writes_and_reports_locked() {
    let mut store = Store::in_memory(Settings::<DemoSettings>::default(), "neutral session");
    assert!(store.is_locked());
    assert!(!store.is_dirty());
    assert!(matches!(store.save_if_dirty(), SaveOutcome::Clean));

    store.edit(|s| s.game.volume = 50);
    assert!(store.is_dirty());
    assert!(matches!(store.save_if_dirty(), SaveOutcome::Locked(_)));
    assert!(
        store
            .status_note()
            .expect("locked status note")
            .contains("neutral session")
    );
}

#[test]
fn store_lock_transitions_writable_to_locked_and_preserves_existing_lock() {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("settings.json");
    let mut store = Store::<DemoSettings>::open(&path, &MigrationContext::default());
    assert!(!store.is_locked());

    store.edit(|s| s.game.volume = 75);
    store.lock(LockReason::Session {
        reason: "boot guard".to_owned(),
    });
    assert!(store.is_locked());
    assert!(store.is_dirty());
    assert!(matches!(store.save_if_dirty(), SaveOutcome::Locked(_)));
    assert!(!path.exists(), "locked store must never write disk");

    // Second lock must preserve the original reason.
    store.lock(LockReason::Session {
        reason: "later reason".to_owned(),
    });
    let note = store.status_note().expect("locked note");
    assert!(note.contains("boot guard"));
    assert!(!note.contains("later reason"));
}

#[test]
fn store_lock_preserves_prior_save_error() {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("settings.json");
    let mut store = Store::<DemoSettings>::open(&path, &MigrationContext::default());

    // Make the settings path a read-only file after open so the save fails.
    std::fs::write(&path, b"{}").expect("seed");
    let mut perms = std::fs::metadata(&path).expect("meta").permissions();
    perms.set_readonly(true);
    std::fs::set_permissions(&path, perms).expect("chmod ro");

    store.edit(|s| s.game.volume = 99);
    assert!(matches!(store.save_if_dirty(), SaveOutcome::Failed(_)));
    assert!(store.last_save_error().is_some());

    store.lock(LockReason::Session {
        reason: "locked after failure".to_owned(),
    });
    assert!(store.is_locked());
    assert!(
        store.last_save_error().is_some(),
        "locking must preserve prior save failure"
    );

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o644)).expect("chmod rw");
    }
}

#[cfg(feature = "schema")]
#[test]
fn inline_game_schema_inlines_subschemas_and_rebases_recursive_refs() {
    #[derive(Debug, Clone, Default, Serialize, Deserialize, schemars::JsonSchema)]
    struct Inner {
        enabled: bool,
    }
    #[derive(Debug, Clone, Default, Serialize, Deserialize, schemars::JsonSchema)]
    struct Outer {
        inner: Inner,
    }
    let schema = kit_settings::inline_game_schema::<Outer>();
    assert!(schema.get("$schema").is_none());
    assert!(schema.get("$defs").is_none());
    assert_eq!(schema["properties"]["inner"]["type"], "object");

    #[derive(Debug, Clone, Default, Serialize, Deserialize, schemars::JsonSchema)]
    struct RecursiveGame {
        #[serde(default)]
        label: String,
        #[serde(default)]
        child: Option<Box<RecursiveGame>>,
    }
    impl GameSettings for RecursiveGame {
        fn migrations() -> Chain<Settings<Self>> {
            Chain::start(1, DecodeMode::Strict)
        }
        fn schema() -> serde_json::Value {
            kit_settings::inline_game_schema::<Self>()
        }
    }

    let full = kit_settings::settings_schema::<RecursiveGame>();
    let validator = jsonschema::validator_for(&full).expect("valid rebased recursive schema");
    let valid_doc = serde_json::json!({
        "format_version": 1,
        "game": {
            "label": "root",
            "child": { "label": "leaf", "child": null }
        }
    });
    assert!(validator.is_valid(&valid_doc));

    let invalid_doc = serde_json::json!({
        "format_version": 1,
        "game": {
            "label": "root",
            "child": { "label": 123 }
        }
    });
    assert!(!validator.is_valid(&invalid_doc));

    // Literal JSON inside `default` containing `{"$ref": "#"}` must NOT be rewritten.
    fn literal_ref_default() -> serde_json::Value {
        serde_json::json!({ "$ref": "#" })
    }
    #[derive(Debug, Clone, Default, Serialize, Deserialize, schemars::JsonSchema)]
    struct WithLiteralDefault {
        #[serde(default = "literal_ref_default")]
        raw: serde_json::Value,
    }
    let lit = kit_settings::inline_game_schema::<WithLiteralDefault>();
    assert_eq!(lit["properties"]["raw"]["default"]["$ref"], "#");
}
