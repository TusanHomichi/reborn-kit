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

#[cfg(feature = "schema")]
#[test]
fn inline_game_schema_inlines_subschemas_and_strips_dollar_schema() {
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
}
