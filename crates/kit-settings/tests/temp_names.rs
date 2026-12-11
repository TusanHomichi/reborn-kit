//! A stale temporary file at the exact name a save tries first is skipped,
//! not reused and not fatal.
//!
//! This file holds a single test on purpose: an integration test file is
//! its own process, so the save's per-process sequence starts at zero and
//! its first temporary name is known. A second test here would race it.

use kit_diag::DecodeMode;
use kit_settings::{Chain, GameSettings, MigrationContext, SaveOutcome, Settings, Store};
use serde::{Deserialize, Serialize};
use std::fs;

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
struct Tiny {
    #[serde(default)]
    level: u8,
}

impl GameSettings for Tiny {
    const LEGACY_VERSION_KEY: Option<&'static str> = None;
    const MISSING_VERSION: Option<u32> = None;

    fn migrations() -> Chain<Settings<Self>> {
        Chain::start(1, DecodeMode::Strict)
    }
}

#[test]
fn a_stale_temporary_at_the_first_name_is_skipped() {
    let d = tempfile::tempdir().expect("tempdir");
    let path = d.path().join("settings.json");
    let first = d
        .path()
        .join(format!("settings.json.{}-0.tmp", std::process::id()));
    fs::write(&first, b"stale").expect("write");
    let mut store = Store::<Tiny>::open(&path, &MigrationContext::default());
    store.edit(|s| s.game.level = 2);
    assert!(matches!(store.save_if_dirty(), SaveOutcome::Saved));
    assert_eq!(fs::read(&first).expect("read"), b"stale");
}
