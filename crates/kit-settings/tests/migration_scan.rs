//! Regression test proving an unreadable `PackCatalog` converted via
//! `MigrationScan::from_catalog` locks legacy settings migrations as
//! `LockReason::IncompleteContext` and leaves the legacy file untouched.

use kit_pack::catalog::PackCatalog;
use kit_pack::discovery::ScanPath;
use kit_pack::manifest::GameExt;
use kit_settings::{Chain, GameSettings, LockReason, MigrationScan, ModSettings, Settings, Store};
use serde::{Deserialize, Serialize};
use std::fs;

#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct TestExt {}

impl GameExt for TestExt {
    const NAMESPACE: &'static str = "test";
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct LegacyV1 {
    format_version: u32,
    volume: u8,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct CurrentGame {
    volume: u8,
}

impl GameSettings for CurrentGame {
    fn migrations() -> Chain<Settings<Self>> {
        Chain::<LegacyV1>::start(1, kit_diag::DecodeMode::Strict).then(
            kit_diag::DecodeMode::Strict,
            |v1, _cx| {
                Ok(Settings::new(
                    ModSettings::default(),
                    CurrentGame { volume: v1.volume },
                ))
            },
        )
    }
}

#[cfg(unix)]
#[test]
fn incomplete_catalog_scan_locks_legacy_settings_migration() {
    use std::os::unix::fs::symlink;

    let tmp = tempfile::tempdir().unwrap();
    let broken_link = tmp.path().join("broken-pack");
    symlink(tmp.path().join("missing-target"), &broken_link).unwrap();

    let catalog = PackCatalog::<TestExt>::scan(&[ScanPath::Pack(broken_link)], &[]);
    assert!(catalog.incomplete().is_some());

    let scan = MigrationScan::from_catalog(&catalog);
    assert!(scan.gap().is_some());

    let settings_path = tmp.path().join("settings.json");
    let legacy_raw = r#"{"format_version":1,"volume":77}"#;
    fs::write(&settings_path, legacy_raw).unwrap();

    let store = Store::<CurrentGame>::open(&settings_path, &scan);
    assert_eq!(store.settings().game.volume, 77);
    assert!(matches!(
        store,
        Store::Locked(ref locked) if matches!(locked.reason(), LockReason::IncompleteContext { .. })
    ));
    assert!(store.load_notice().is_some());
    // Original legacy file stays untouched on disk.
    assert_eq!(fs::read_to_string(&settings_path).unwrap(), legacy_raw);
}
