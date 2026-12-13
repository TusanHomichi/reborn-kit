//! Both settings chains: legacy files migrate to the unified layout with
//! explicit mod entries, nothing is written until the first save, and
//! anything contradictory, unknown or newer is set aside or locked rather
//! than guessed at. Every value is invented.

use kit_pack::manifest::{PackId, PackKind, Relations};
use kit_pack::resolver::{
    Candidate, ModEntry, ModInfo, PlanStatus, ResolveInput, Strategy, resolve,
};
use kit_settings::{
    Damage, KnownPack, LockReason, MigrationContext, Notice, Persistence, SaveOutcome, Store, load,
};
use kit_test_consumers::cartridge::settings::CartridgeSettings;
use kit_test_consumers::native::settings::NativeSettings;
use std::fs;
use std::path::PathBuf;

const CARTRIDGE_V1: &str = r#"{
  "format_version": 1,
  "graphics": { "aspect": "widescreen", "scale": 4 },
  "audio": { "volume_pct": 65, "muted": false },
  "mods": {
    "enabled": ["quiet-start"],
    "disabled": ["loud-bells"],
    "load_order": ["bigger-shops", "quiet-start"]
  }
}"#;

const CARTRIDGE_V2: &str = r#"{
  "format_version": 2,
  "graphics": { "aspect": "original", "scale": 3, "ui_percent": 125 },
  "audio": { "volume_pct": 90, "muted": true, "quiet_in_background": true },
  "mods": {
    "enabled": [],
    "disabled": ["loud-bells"],
    "load_order": ["loud-bells", "bigger-shops"]
  }
}"#;

const NATIVE_V1: &str = r#"{
  "version": 1,
  "graphics": { "fullscreen": true, "aspect": "stretch" },
  "audio": { "volume": 70 },
  "load_list": ["core-sim", "packs/lantern-quest", "night-market"],
  "launcher_seen": true
}"#;

fn id(s: &str) -> PackId {
    PackId::new(s).expect("id")
}

fn known(raw: &str, kind: PackKind, path: &str, enabled_by_default: bool) -> KnownPack {
    KnownPack {
        id: id(raw),
        kind,
        path: path.into(),
        enabled_by_default,
    }
}

fn cartridge_context() -> MigrationContext {
    MigrationContext {
        packs: vec![
            known("base", PackKind::Base, "base", true),
            known("bigger-shops", PackKind::Overlay, "mods/bigger-shops", true),
            known("quiet-start", PackKind::Overlay, "mods/quiet-start", true),
            known("loud-bells", PackKind::Overlay, "mods/loud-bells", true),
            known(
                "off-by-default",
                PackKind::Overlay,
                "mods/off-by-default",
                false,
            ),
            known(
                "other-world",
                PackKind::TotalConversion,
                "mods/other-world",
                false,
            ),
        ],
    }
}

fn native_context() -> MigrationContext {
    MigrationContext {
        packs: vec![
            known("core-sim", PackKind::Base, "packs/core-sim", true),
            known("sandbox", PackKind::Sandbox, "packs/sandbox", true),
            known(
                "lantern-quest",
                PackKind::Overlay,
                "packs/lantern-quest",
                true,
            ),
            known("night-market", PackKind::Overlay, "mods/night-market", true),
            known("unused-pack", PackKind::Overlay, "mods/unused-pack", true),
        ],
    }
}

fn entries(list: &[(&str, bool)]) -> Vec<ModEntry> {
    list.iter()
        .map(|(raw, enabled)| ModEntry {
            id: id(raw),
            enabled: *enabled,
        })
        .collect()
}

fn write(text: &str) -> (tempfile::TempDir, PathBuf) {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("settings.json");
    fs::write(&path, text).expect("write");
    (dir, path)
}

#[test]
fn cartridge_v1_migrates_through_v2_and_keeps_the_original_on_first_save() {
    let (dir, path) = write(CARTRIDGE_V1);
    let mut store = Store::<CartridgeSettings>::open(&path, &cartridge_context());
    assert!(
        store
            .load_notice()
            .is_some_and(|n| n.contains("from version 1 to 3")),
        "{:?}",
        store.load_notice()
    );
    let s = store.settings();
    assert_eq!(s.game.graphics.aspect, "widescreen");
    assert_eq!(s.game.graphics.ui_percent, 100, "v2 default added");
    assert_eq!(
        s.mods.entries,
        entries(&[
            ("bigger-shops", true),
            ("quiet-start", true),
            ("loud-bells", false),
            ("off-by-default", false),
            ("other-world", false),
        ])
    );
    assert_eq!(fs::read_to_string(&path).expect("read"), CARTRIDGE_V1);

    assert!(
        matches!(store.save_if_dirty(), SaveOutcome::Clean),
        "a migration alone writes nothing"
    );
    store.edit(|s| s.game.audio.muted = true);
    let settings = store.settings().clone();
    assert!(matches!(store.save_if_dirty(), SaveOutcome::Saved));
    assert_eq!(
        fs::read_to_string(dir.path().join("settings.json.v1.bak")).expect("bak"),
        CARTRIDGE_V1
    );
    let again = load::<CartridgeSettings>(&path, &cartridge_context());
    assert!(again.notices.is_empty());
    assert_eq!(again.settings, settings);
}

#[test]
fn incomplete_discovery_keeps_legacy_settings_until_a_full_scan() {
    let (dir, path) = write(CARTRIDGE_V1);
    let mut partial = cartridge_context();
    partial.packs.truncate(1);
    let direct = load::<CartridgeSettings>(&path, &cartridge_context());
    let mut store = Store::<CartridgeSettings>::open(&path, partial.incomplete("scan failed"));
    assert_eq!(store.settings().game.audio.volume_pct, 65);
    assert_ne!(store.settings().mods.entries, direct.settings.mods.entries);
    assert!(store.status_note().unwrap().contains("scan failed"));
    let Store::Locked(locked) = &store else {
        panic!("provisional migration was writable")
    };
    assert!(locked.from_file());
    assert!(matches!(
        locked.reason(),
        LockReason::IncompleteContext { error: None, .. }
    ));
    store.edit(|s| s.game.audio.muted = true);
    assert!(matches!(store.save_if_dirty(), SaveOutcome::Locked(_)));
    assert!(store.settings().game.audio.muted);
    assert_eq!(fs::read_to_string(&path).unwrap(), CARTRIDGE_V1);
    assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 1);

    let again = load::<CartridgeSettings>(&path, &cartridge_context());
    assert!(matches!(again.persistence, Persistence::Writable(_)));
    assert_eq!(again.settings, direct.settings);
}

#[test]
fn incomplete_discovery_does_not_quarantine_a_failed_step() {
    let contradictory = CARTRIDGE_V2.replace(r#""enabled": []"#, r#""enabled": ["loud-bells"]"#);
    let (dir, path) = write(&contradictory);
    let loaded =
        load::<CartridgeSettings>(&path, MigrationContext::default().incomplete("scan failed"));
    assert!(!loaded.from_file);
    assert!(matches!(loaded.notices.as_slice(), [Notice::Locked(reason)]
        if matches!(**reason, LockReason::IncompleteContext { error: Some(_), .. })));
    assert!(matches!(loaded.persistence, Persistence::Locked(_)));
    assert_eq!(fs::read_to_string(&path).unwrap(), contradictory);
    assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 1);
}

#[test]
fn cartridge_v2_entries_resolve_without_new_pack_surprises() {
    let (_dir, path) = write(CARTRIDGE_V2);
    let loaded = load::<CartridgeSettings>(&path, &cartridge_context());
    assert_eq!(loaded.settings.game.audio.volume_pct, 90);
    assert_eq!(
        loaded.settings.mods.entries,
        entries(&[
            ("loud-bells", false),
            ("bigger-shops", true),
            ("off-by-default", false),
            ("other-world", false),
            ("quiet-start", true),
        ])
    );
    let infos: Vec<ModInfo> = cartridge_context()
        .packs
        .iter()
        .map(|p| ModInfo {
            id: p.id.clone(),
            version: semver::Version::new(1, 0, 0),
            kind: p.kind,
            relations: Relations::default(),
            source: p.path.display().to_string(),
        })
        .collect();
    let (root, mods) = infos.split_first().expect("base first");
    let candidates: Vec<Candidate> = mods.iter().cloned().map(Candidate::Valid).collect();
    let plan = resolve(
        &ResolveInput {
            roots: std::slice::from_ref(root),
            default_root: Some(&root.id),
            candidates: &candidates,
            entries: &loaded.settings.mods.entries,
        },
        Strategy::MinimalDisplacement,
    );
    assert_eq!(plan.status, PlanStatus::Ready);
    assert!(plan.adjustments.is_empty(), "{:?}", plan.adjustments);
    let order: Vec<&str> = plan.load_order.iter().map(PackId::as_str).collect();
    assert_eq!(order, ["base", "bigger-shops", "quiet-start"]);
}

#[test]
fn contradictory_or_unknown_legacy_content_is_set_aside_not_guessed() {
    let contradictory = CARTRIDGE_V2.replace(r#""enabled": []"#, r#""enabled": ["loud-bells"]"#);
    let (_dir, path) = write(&contradictory);
    let loaded = load::<CartridgeSettings>(&path, &cartridge_context());
    let [
        Notice::Damaged {
            damage: Damage::Migration(_),
            kept_as,
        },
    ] = &loaded.notices[..]
    else {
        panic!("{:?}", loaded.notices)
    };
    assert_eq!(fs::read_to_string(kept_as).expect("kept"), contradictory);
    assert!(!path.exists());

    let unknown = CARTRIDGE_V1.replace(r#""muted": false"#, r#""muted": false, "boost": 3"#);
    let (_dir, path) = write(&unknown);
    let loaded = load::<CartridgeSettings>(&path, &cartridge_context());
    let [
        Notice::Damaged {
            damage: Damage::Layout(e),
            ..
        },
    ] = &loaded.notices[..]
    else {
        panic!("{:?}", loaded.notices)
    };
    assert_eq!(e.pointer.to_string(), "/audio/boost");
}

#[test]
fn a_newer_cartridge_file_is_locked_and_untouched() {
    let newer = r#"{"format_version": 4, "mods": {"entries": []}, "game": {}, "cloud": true}"#;
    let (dir, path) = write(newer);
    let mut store = Store::<CartridgeSettings>::open(&path, &cartridge_context());
    assert!(matches!(store.save_if_dirty(), SaveOutcome::Clean));
    store.edit(|s| s.game.audio.muted = true);
    assert!(matches!(store.save_if_dirty(), SaveOutcome::Locked(_)));
    assert_eq!(fs::read_to_string(&path).expect("read"), newer);
    assert_eq!(fs::read_dir(dir.path()).expect("dir").count(), 1);
}

#[test]
fn native_pack_order_becomes_a_root_and_explicit_entries() {
    let (_dir, path) = write(NATIVE_V1);
    let loaded = load::<NativeSettings>(&path, &native_context());
    let [
        Notice::Migrated {
            from: 1,
            to: 2,
            dropped,
        },
    ] = &loaded.notices[..]
    else {
        panic!("{:?}", loaded.notices)
    };
    assert_eq!(
        dropped.iter().map(ToString::to_string).collect::<Vec<_>>(),
        ["/launcher_seen"],
        "reported, not silent"
    );
    let mods = &loaded.settings.mods;
    assert_eq!(mods.root, Some(id("core-sim")));
    assert_eq!(
        mods.entries,
        entries(&[
            ("lantern-quest", true),
            ("night-market", true),
            ("unused-pack", false)
        ])
    );
    assert!(loaded.settings.game.graphics.fullscreen);
    assert!(matches!(loaded.persistence, Persistence::Writable(_)));
    assert_eq!(fs::read_to_string(&path).expect("read"), NATIVE_V1);
}

#[test]
fn native_names_no_discovered_pack_has_are_kept_not_refused() {
    let (_dir, path) = write(&NATIVE_V1.replace(
        r#"["core-sim", "packs/lantern-quest", "night-market"]"#,
        r#"["lost-root", "packs/deleted-pack", "gone-mod", "night-market"]"#,
    ));
    let loaded = load::<NativeSettings>(&path, &native_context());
    assert!(
        matches!(loaded.notices[..], [Notice::Migrated { from: 1, .. }]),
        "{:?}",
        loaded.notices
    );
    let mods = &loaded.settings.mods;
    assert_eq!(mods.root, Some(id("lost-root")), "kept for the resolver");
    assert_eq!(
        mods.entries,
        entries(&[
            ("gone-mod", true),
            ("night-market", true),
            ("lantern-quest", false),
            ("unused-pack", false)
        ])
    );
    assert_eq!(
        loaded.settings.game.extra_packs,
        [PathBuf::from("packs/deleted-pack")],
        "a path is a place to look, never an id"
    );
}

#[test]
fn a_native_file_written_before_extra_packs_loads_as_none() {
    let (_dir, path) = write(
        r#"{"format_version": 2, "mods": {"root": "core-sim", "entries": []},
            "game": {"graphics": {"fullscreen": false, "aspect": "keep"}, "audio": {"volume": 50}}}"#,
    );
    let loaded = load::<NativeSettings>(&path, &native_context());
    assert!(loaded.notices.is_empty(), "{:?}", loaded.notices);
    assert!(loaded.settings.game.extra_packs.is_empty());
    assert_eq!(loaded.settings.game.audio.volume, 50);
}

#[test]
fn native_blank_repeated_or_misplaced_pack_order_is_set_aside() {
    for bad in [
        NATIVE_V1.replace("\"night-market\"]", "\"lantern-quest\"]"),
        NATIVE_V1.replace("\"night-market\"]", "\"night-market\", \" \"]"),
        NATIVE_V1.replace("\"night-market\"]", "\"gone-mod\", \"gone-mod\"]"),
        NATIVE_V1.replace("\"night-market\"]", "\"old/path\", \"old/path\"]"),
        NATIVE_V1.replace("\"night-market\"]", "\"sandbox\"]"),
        NATIVE_V1.replace("\"core-sim\", ", ""),
        NATIVE_V1.replace("\"core-sim\", ", "\"lost-root\", \"lost-root\", "),
    ] {
        let (_dir, path) = write(&bad);
        let loaded = load::<NativeSettings>(&path, &native_context());
        assert!(
            matches!(loaded.notices[..], [Notice::Damaged { .. }]),
            "{bad}: {:?}",
            loaded.notices
        );
        assert!(!path.exists());
    }
}

#[test]
fn a_native_file_without_any_version_is_v1() {
    let (_dir, path) = write(r#"{"load_list": ["sandbox"]}"#);
    let loaded = load::<NativeSettings>(&path, &native_context());
    assert!(matches!(
        loaded.notices[..],
        [Notice::Migrated { from: 1, .. }]
    ));
    assert_eq!(loaded.settings.mods.root, Some(id("sandbox")));
}

#[test]
fn a_cartridge_file_without_a_version_is_v2_and_keeps_its_v2_options() {
    let unversioned = r#"{
  "graphics": { "ui_percent": 150 },
  "audio": { "quiet_in_background": true },
  "mods": { "disabled": ["loud-bells"] }
}"#;
    let (_dir, path) = write(unversioned);
    let loaded = load::<CartridgeSettings>(&path, &cartridge_context());
    assert!(
        matches!(
            loaded.notices[..],
            [Notice::Migrated { from: 2, to: 3, .. }]
        ),
        "{:?}",
        loaded.notices
    );
    assert!(matches!(loaded.persistence, Persistence::Writable(_)));
    let game = &loaded.settings.game;
    assert_eq!(game.graphics.ui_percent, 150);
    assert_eq!(game.graphics.scale, 3, "v2 default");
    assert!(game.audio.quiet_in_background);
    assert!(
        loaded
            .settings
            .mods
            .entries
            .iter()
            .any(|e| e.id == id("loud-bells") && !e.enabled)
    );
    assert_eq!(fs::read_to_string(&path).expect("read"), unversioned);
}

#[test]
fn a_missing_root_directory_locks_the_migration_until_that_root_is_found() {
    // A different root is already installed. An unresolved first path
    // must not turn into a successful migration with an implicit root.
    let directory = tempfile::tempdir().unwrap();
    let absolute = directory.path().join("elsewhere").join("local root");
    for path in [PathBuf::from("spare/old-root"), absolute] {
        let path = path.to_str().unwrap();
        let mut original: serde_json::Value = serde_json::from_str(NATIVE_V1).unwrap();
        original["load_list"][0] = path.into();
        let original = original.to_string();
        let (dir, settings_file) = write(&original);
        let mut cx = native_context();
        let mut store = Store::<NativeSettings>::open(&settings_file, &cx);
        let Store::Locked(locked) = &store else {
            panic!("a missing root directory allowed a writable migration");
        };
        assert!(!locked.from_file());
        assert!(matches!(
            locked.reason(),
            LockReason::IncompleteContext { error: Some(_), .. }
        ));
        assert!(store.status_note().unwrap().contains("/load_list/0"));
        store.edit(|s| s.game.audio.volume = 40);
        assert!(matches!(store.save_if_dirty(), SaveOutcome::Locked(_)));
        assert_eq!(fs::read_to_string(&settings_file).unwrap(), original);
        assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 1);

        cx.packs
            .push(known("restored-root", PackKind::Base, path, true));
        let again = load::<NativeSettings>(&settings_file, &cx);
        assert!(matches!(again.persistence, Persistence::Writable(_)));
        assert!(matches!(
            again.notices[..],
            [Notice::Migrated { from: 1, .. }]
        ));
        assert_eq!(again.settings.mods.root, Some(id("restored-root")));
        assert!(again.settings.game.extra_packs.is_empty());
        assert_eq!(again.settings.game.audio.volume, 70);
        assert_eq!(fs::read_to_string(&settings_file).unwrap(), original);
    }
}
