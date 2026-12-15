//! The native consumer: one mount for the game and the checker, and seven
//! defects an earlier loader let through, each now refused fail-closed.

mod common;

use common::*;
use kit_diag::{DecodeErrorKind, SourceMap};
use kit_pack::discovery::{DiscoveryEntry, ScanPath, open_pack};
use kit_pack::error::PatchErrorKind;
use kit_pack::key::Key;
use kit_pack::loader::{LoadOptions, check, load};
use kit_pack::manifest::{PackId, PackKind};
use kit_pack::report::{KitPackErrorKind, Report};
use kit_pack::resolver::{Adjustment, ModEntry, PlanError, PlanStatus};
use kit_pack::source::MemorySource;
use kit_settings::{KnownPack, MigrationContext, ModSettings, Notice, Settings};
use kit_test_consumers::native::settings::NativeSettings;
use kit_test_consumers::native::{Mounted, NativeExt, Npc, content_spec, mount};
use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use std::sync::Arc;

fn root() -> MemorySource {
    MemorySource::new("root")
        .with("mod.json", manifest("base-sim", "base", &json!({})))
        .with(
            "data/factions.json",
            r#"{"guild": {"name": "Guild"}, "watch": {"name": "Watch", "hostile": false}}"#,
        )
        .with(
            "data/npcs/town.json",
            r#"{"guard": {"name": "Guard", "faction": "watch"},
                "smith": {"name": "Smith", "faction": "guild"}}"#,
        )
        .with(
            "data/npcs/docks.json",
            r#"{"captain": {"name": "Captain", "faction": "guild"}}"#,
        )
        .with(
            "data/dialogue/market.json",
            r#"{"market.greet": {"speaker": "smith", "text": "Welcome."}}"#,
        )
        .with(
            "data/dialogue/gate.json",
            r#"{"gate.halt": {"speaker": "guard", "text": "Halt."}}"#,
        )
        .with(
            "maps/town.json",
            r#"{"name": "town", "tiles": [[1, 2], [3, 4]]}"#,
        )
        .with("maps/docks.json", r#"{"name": "docks", "tiles": [[5]]}"#)
}

fn mod_dir(mods: &Path, id: &str, files: &[(&str, &str)]) {
    let manifest = manifest(id, "overlay", &json!({}));
    let mut all: Vec<(&str, &[u8])> = vec![("mod.json", &manifest)];
    all.extend(files.iter().map(|(p, b)| (*p, b.as_bytes())));
    write_dir(&mods.join(id), &all);
}

fn mount_in(mods: &Path, entries: &[ModEntry]) -> (Mounted, SourceMap) {
    let mut sources = SourceMap::new();
    let root = open::<NativeExt>(root(), &mut sources);
    let places = [ScanPath::Folder(mods.to_path_buf())];
    let mods = ModSettings {
        root: None,
        entries: entries.to_vec(),
    };
    let mounted = mount(&content_spec(), &[&root], &places, &[], &mods, &mut sources);
    (mounted, sources)
}

/// Loads the root and one in-memory overlay, composing lazy maps too.
fn run(files: &[(&str, &str)]) -> Result<(), Report> {
    let mut sources = SourceMap::new();
    let root = open::<NativeExt>(root(), &mut sources);
    let mods = open::<NativeExt>(overlay("edit", &json!({}), files), &mut sources);
    let report = check(
        &content_spec(),
        &[&root, &mods],
        &LoadOptions::default(),
        &mut sources,
    );
    if report.errors.is_empty() {
        Ok(())
    } else {
        Err(report)
    }
}

fn patch_kind(report: &Report) -> &PatchErrorKind {
    match only(report) {
        KitPackErrorKind::Patch(kind) => kind,
        other => panic!("patch error expected, got {other:?}"),
    }
}

#[test]
fn new_packs_mount_enabled_and_references_are_checked_after_every_pack() {
    let dir = tempfile::tempdir().expect("tempdir");
    let mods = dir.path();
    mod_dir(
        mods,
        "night-market",
        &[(
            "patches/data/npcs/market.json",
            r#"{"$add": {"vendor": {"name": "Vendor", "faction": "guild"}}}"#,
        )],
    );
    let (mounted, _) = mount_in(mods, &[]);
    assert_eq!(mounted.plan.status, PlanStatus::Ready);
    assert_eq!(mounted.plan.entries.len(), 1);
    assert!(mounted.plan.entries[0].enabled, "new packs start enabled");
    let content = mounted.content.expect("loads");
    let npcs: Vec<(Key, Npc)> = content.rows("npcs").expect("rows");
    assert!(
        npcs.iter()
            .any(|(k, n)| *k == Key::str("vendor") && n.faction == "guild")
    );

    mod_dir(
        mods,
        "purge",
        &[("patches/data/factions.json", r#"{"$delete": ["guild"]}"#)],
    );
    let (mounted, sources) = mount_in(mods, &[]);
    let report = mounted.report.expect("dangling references refused");
    let rendered = report.render(&sources);
    for file in [
        "root/data/npcs/town.json:",
        "night-market/patches/data/npcs/market.json:1:",
    ] {
        assert!(rendered.contains(file), "{file} in {rendered}");
    }
    assert!(
        report
            .errors
            .iter()
            .all(|e| matches!(*e.kind, KitPackErrorKind::Constraint(_))),
        "{report:?}"
    );
    let mut pointers: Vec<String> = report.errors.iter().map(|e| e.pointer()).collect();
    pointers.sort();
    assert_eq!(
        pointers,
        ["/$add/vendor/faction", "/captain/faction", "/smith/faction"],
        "each dangling reference is located where it is spelled"
    );
    assert!(
        report
            .errors
            .iter()
            .all(|e| e.pack.as_ref().is_some_and(|p| p.as_str() == "purge")),
        "blamed on the pack that deleted the target"
    );
}

/// Defect 1: a delete marker of `false` was silently ignored.
#[test]
fn defect_1_delete_false_is_rejected_not_ignored() {
    let report = run(&[(
        "patches/data/dialogue/market.json",
        r#"{"market.greet": {"$delete": false}}"#,
    )])
    .expect_err("refused");
    assert_eq!(
        patch_kind(&report),
        &PatchErrorKind::UnknownDirective("$delete".into()),
        "records are deleted from their table, never by a marker"
    );
    assert_eq!(report.errors[0].pointer(), "/market.greet/$delete");
    let report = run(&[("patches/data/dialogue/market.json", r#"{"$delete": false}"#)])
        .expect_err("refused");
    assert_eq!(
        patch_kind(&report),
        &PatchErrorKind::BadDirectiveValue("$delete")
    );
    assert_eq!(report.errors[0].pointer(), "/$delete");
    for legacy in [
        r#"{"market.greet": {"_delete": false}}"#,
        r#"{"market.greet": {"_delete": true}}"#,
    ] {
        let report = run(&[("patches/data/dialogue/market.json", legacy)]).expect_err("refused");
        assert_eq!(
            patch_kind(&report),
            &PatchErrorKind::UnknownField("_delete".into())
        );
        assert_eq!(report.errors[0].pointer(), "/market.greet/_delete");
    }
}

/// Defect 2: discovery dropped broken folders and duplicate ids silently.
#[test]
fn defect_2_discovery_reports_every_folder_and_duplicate() {
    let dir = tempfile::tempdir().expect("tempdir");
    let mods = dir.path();
    mod_dir(mods, "good", &[]);
    write_dir(&mods.join("broken"), &[("mod.json", b"{\"id\": ")]);
    write_dir(&mods.join("legacy"), &[("pack.json", b"{}")]);
    write_dir(&mods.join("empty"), &[("readme.txt", b"hi")]);
    write_dir(&mods.join("_private"), &[("pack.json", b"{}")]);
    write_dir(mods, &[("notes.txt", b"stray")]);
    let twin = manifest("twin", "overlay", &json!({}));
    write_dir(&mods.join("twin-a"), &[("mod.json", &twin)]);
    write_dir(&mods.join("twin-b"), &[("mod.json", &twin)]);

    let (mounted, _) = mount_in(mods, &[]);
    let ignored: Vec<&str> = mounted
        .ignored
        .iter()
        .map(|(label, _)| Path::new(label).file_name().unwrap().to_str().unwrap())
        .collect();
    assert_eq!(ignored, ["empty", "notes.txt"]);
    let errors = &mounted.plan.errors;
    let invalid: Vec<&KitPackErrorKind> = mounted
        .plan
        .invalid
        .iter()
        .map(|p| &*p.error.kind)
        .collect();
    assert!(
        matches!(
            invalid[..],
            [
                KitPackErrorKind::Syntax(_),
                KitPackErrorKind::LegacyManifest { .. }
            ]
        ),
        "{invalid:?}"
    );
    assert!(errors.iter().any(|e| matches!(
        e,
        PlanError::DuplicateId { id, sources } if id.as_str() == "twin" && sources.len() == 2
    )));
}

/// One broken folder isolates itself: the other packs load, the player's
/// entry for the id its manifest claims keeps its flag and place, and the
/// failure is listed with that id.
#[test]
fn a_broken_pack_never_blocks_the_others_and_keeps_its_entry() {
    let dir = tempfile::tempdir().expect("tempdir");
    let mods = dir.path();
    mod_dir(mods, "good", &[]);
    mod_dir(mods, "later", &[]);
    // Valid JSON whose `id` reads, but the manifest lacks its other fields.
    write_dir(
        &mods.join("half"),
        &[("mod.json", br#"{"schema_version": 1, "id": "half"}"#)],
    );
    let entries =
        [("good", true), ("half", true), ("later", false)].map(|(id, enabled)| ModEntry {
            id: PackId::new(id).expect("id"),
            enabled,
        });
    let (mounted, _) = mount_in(mods, &entries);
    let plan = &mounted.plan;
    assert_eq!(plan.status, PlanStatus::Ready, "{:?}", plan.errors);
    let order: Vec<&str> = plan.load_order.iter().map(PackId::as_str).collect();
    assert_eq!(order, ["base-sim", "good"]);
    assert!(mounted.content.is_some(), "{:?}", mounted.report);
    assert_eq!(plan.entries, entries);
    let [broken] = plan.invalid.as_slice() else {
        panic!("{:?}", plan.invalid)
    };
    assert_eq!(broken.id.as_ref().map(PackId::as_str), Some("half"));
    assert!(
        matches!(*broken.error.kind, KitPackErrorKind::Decode(_)),
        "{:?}",
        broken.error
    );
}

fn migrate(
    dir: &Path,
    load_list: &[&str],
    known: &[(&str, PackKind, &str)],
) -> Settings<NativeSettings> {
    let path = dir.join("settings.json");
    let v1 = json!({"version": 1, "load_list": load_list});
    std::fs::write(&path, v1.to_string()).expect("write");
    let cx = MigrationContext {
        packs: known
            .iter()
            .map(|(id, kind, at)| KnownPack {
                id: PackId::new(id).expect("id"),
                kind: *kind,
                path: dir.join(at),
                enabled_by_default: true,
            })
            .collect(),
    };
    let loaded = kit_settings::load::<NativeSettings>(&path, &cx);
    assert!(
        matches!(loaded.notices[..], [Notice::Migrated { from: 1, .. }]),
        "{:?}",
        loaded.notices
    );
    loaded.settings
}

/// Issue #4 item 10 requires the resolver to account for every migrated
/// entry. Only a complete scan can prove which ids are gone.
#[test]
fn a_migrated_list_naming_missing_packs_mounts_and_reports_each() {
    let dir = tempfile::tempdir().expect("tempdir");
    let mods = dir.path().join("mods");
    mod_dir(&mods, "good", &[]);
    mod_dir(&dir.path().join("elsewhere"), "far", &[]);
    let lost = dir.path().join("lost/pack");
    let settings = migrate(
        dir.path(),
        &[
            "base-sim",
            "gone-mod",
            "elsewhere/far",
            lost.to_str().expect("utf-8"),
            "good",
        ],
        &[
            ("base-sim", PackKind::Base, "root"),
            ("good", PackKind::Overlay, "mods/good"),
        ],
    );
    assert_eq!(
        settings.game.extra_packs,
        [PathBuf::from("elsewhere/far"), lost.clone()]
    );
    let mut sources = SourceMap::new();
    let root = open::<NativeExt>(root(), &mut sources);
    let places = settings.game.scan_paths(dir.path());
    let mounted = mount(
        &content_spec(),
        &[&root],
        &places,
        &[],
        &settings.mods,
        &mut sources,
    );
    let plan = &mounted.plan;
    assert_eq!(plan.status, PlanStatus::Ready, "{:?}", plan.errors);
    let order: Vec<&str> = plan.load_order.iter().map(PackId::as_str).collect();
    assert_eq!(order, ["base-sim", "good", "far"], "an extra pack is found");
    assert!(mounted.content.is_some(), "{:?}", mounted.report);
    let gone = PackId::new("gone-mod").expect("id");
    assert!(
        plan.adjustments
            .contains(&Adjustment::UnverifiedEntryKept { id: gone.clone() })
    );
    assert!(plan.entries.iter().any(|entry| entry.id == gone));
    let [missing] = plan.invalid.as_slice() else {
        panic!("{:?}", plan.invalid)
    };
    assert_eq!(missing.source, lost.display().to_string());
    assert_eq!(missing.id, None);
    assert!(missing.is_unreadable());

    // The restored location identifies itself. It cannot be the absent
    // mod, so a rescan of the persisted list can now drop that id.
    mod_dir(&dir.path().join("lost"), "pack", &[]);
    let mut saved = settings.mods;
    saved.entries.clone_from(&plan.entries);
    let rescanned = mount(
        &content_spec(),
        &[&root],
        &places,
        &[],
        &saved,
        &mut sources,
    );
    let plan = &rescanned.plan;
    assert_eq!(plan.status, PlanStatus::Ready, "{:?}", plan.errors);
    assert!(rescanned.content.is_some(), "{:?}", rescanned.report);
    assert!(plan.invalid.is_empty());
    assert!(plan.entries.iter().all(|entry| entry.id != gone));
    assert!(
        plan.adjustments
            .contains(&Adjustment::StaleEntryDropped { id: gone }),
        "{:?}",
        plan.adjustments
    );
}

#[test]
fn a_migrated_root_that_is_gone_is_the_resolver_s_to_report() {
    let dir = tempfile::tempdir().expect("tempdir");
    let mods = dir.path().join("mods");
    mod_dir(&mods, "good", &[]);
    let settings = migrate(
        dir.path(),
        &["lost-root", "good"],
        &[("good", PackKind::Overlay, "mods/good")],
    );
    let mut sources = SourceMap::new();
    let root = open::<NativeExt>(root(), &mut sources);
    let places = settings.game.scan_paths(dir.path());
    let mounted = mount(
        &content_spec(),
        &[&root],
        &places,
        &[],
        &settings.mods,
        &mut sources,
    );
    let lost = PackId::new("lost-root").expect("id");
    assert!(
        matches!(&mounted.plan.errors[..], [PlanError::UnknownRoot { id }] if *id == lost),
        "{:?}",
        mounted.plan.errors
    );
    assert!(mounted.content.is_none());
}

#[test]
fn a_root_override_naming_another_shipped_root_loads_it() {
    let dir = tempfile::tempdir().expect("tempdir");
    mod_dir(&dir.path().join("mods"), "good", &[]);
    let settings = migrate(
        dir.path(),
        &["sandbox-sim", "good"],
        &[
            ("base-sim", PackKind::Base, "root"),
            ("sandbox-sim", PackKind::Sandbox, "sandbox"),
            ("good", PackKind::Overlay, "mods/good"),
        ],
    );
    assert_eq!(
        settings.mods.root.as_ref().map(PackId::as_str),
        Some("sandbox-sim")
    );
    let mut sources = SourceMap::new();
    let base = open::<NativeExt>(root(), &mut sources);
    let sandbox = open::<NativeExt>(
        root().with("mod.json", manifest("sandbox-sim", "sandbox", &json!({}))),
        &mut sources,
    );
    let places = settings.game.scan_paths(dir.path());
    let mounted = mount(
        &content_spec(),
        &[&base, &sandbox],
        &places,
        &[],
        &settings.mods,
        &mut sources,
    );
    let plan = &mounted.plan;
    assert_eq!(plan.status, PlanStatus::Ready, "{:?}", plan.errors);
    let order: Vec<&str> = plan.load_order.iter().map(PackId::as_str).collect();
    assert_eq!(order, ["sandbox-sim", "good"]);
    assert!(mounted.content.is_some(), "{:?}", mounted.report);
}

/// Defect 3: errors were located by searching the text for the key, so a
/// repeated word pointed at the wrong line.
#[test]
fn defect_3_locations_are_structural_not_textual() {
    let text = "{\n  \"smith\": {\"name\": \"faction\"},\n  \"guard\": {\"faction\": 7}\n}";
    let report = run(&[("patches/data/npcs/town.json", text)]).expect_err("refused");
    assert!(matches!(patch_kind(&report), PatchErrorKind::WrongType(_)));
    assert_eq!(report.errors[0].pointer(), "/guard/faction");
    let mut sources = SourceMap::new();
    let root = open::<NativeExt>(root(), &mut sources);
    let mods = open::<NativeExt>(
        overlay("edit", &json!({}), &[("patches/data/npcs/town.json", text)]),
        &mut sources,
    );
    let report = load(
        &content_spec(),
        &[&root, &mods],
        &LoadOptions::default(),
        &mut sources,
    )
    .expect_err("refused");
    let rendered = report.render(&sources);
    assert!(
        rendered.contains("edit/patches/data/npcs/town.json:3:24"),
        "{rendered}"
    );
}

/// Defect 4: the checker and the game each had a loader, and disagreed.
#[test]
fn defect_4_one_loader_for_mounting_and_checking() {
    let dir = tempfile::tempdir().expect("tempdir");
    let mods = dir.path();
    let files = [
        (
            "patches/data/factions.json",
            r#"{"watch": {"hostile": "yes"}}"#,
        ),
        (
            "patches/maps/docks.json",
            r#"{"tiles": {"cells": [[4, 0, 1]]}}"#,
        ),
    ];
    mod_dir(mods, "mixed", &files);
    let (mounted, _) = mount_in(mods, &[]);
    let game = mounted.report.expect("the game refuses it");
    let offline = run(&files).expect_err("the checker refuses it");
    let pointers = |r: &Report| r.errors.iter().map(|e| e.pointer()).collect::<Vec<_>>();
    assert_eq!(pointers(&game), ["/watch/hostile"]);
    assert_eq!(
        pointers(&offline),
        ["/watch/hostile", "/tiles"],
        "check is load plus every lazy document"
    );

    let fine = [(
        "patches/maps/docks.json",
        r#"{"tiles": {"cells": [[0, 0, 9]]}}"#,
    )];
    run(&fine).expect("valid for the checker");
    let dir = tempfile::tempdir().expect("tempdir");
    mod_dir(dir.path(), "fine", &fine);
    let (mounted, mut sources) = mount_in(dir.path(), &[]);
    let mut content = mounted.content.expect("valid for the game");
    content
        .doc("maps/docks.json", &mut sources)
        .expect("composes");
    assert_eq!(
        file_value(content.value("maps/docks.json"))["tiles"],
        json!([[9]])
    );
}

#[test]
fn a_mod_adds_a_map_and_a_later_mod_extends_it() {
    let dir = tempfile::tempdir().expect("tempdir");
    let mods = dir.path();
    mod_dir(
        mods,
        "cellar",
        &[(
            "patches/maps/cellar.json",
            r#"{"name": "cellar", "tiles": [[1, 1], [1, 0]]}"#,
        )],
    );
    let door = manifest(
        "cellar-door",
        "overlay",
        &json!({"requires": {"cellar": "*"}}),
    );
    write_dir(
        &mods.join("cellar-door"),
        &[
            ("mod.json", &door),
            (
                "patches/maps/cellar.json",
                br#"{"tiles": {"cells": [[1, 1, 7]]}}"#,
            ),
        ],
    );
    let (mounted, mut sources) = mount_in(mods, &[]);
    assert_eq!(mounted.plan.status, PlanStatus::Ready);
    let mut content = mounted.content.expect("loads");
    content
        .doc("maps/cellar.json", &mut sources)
        .expect("composes");
    assert_eq!(
        file_value(content.value("maps/cellar.json"))["tiles"],
        json!([[1, 1], [1, 7]])
    );
}

/// Defect 5: the same id in two files was last-one-wins.
#[test]
fn defect_5_the_same_id_under_different_file_names_is_a_duplicate() {
    let mut sources = SourceMap::new();
    let twice = root().with(
        "data/npcs/docks.json",
        r#"{"captain": {"name": "Captain", "faction": "guild"},
            "guard": {"name": "Other guard", "faction": "guild"}}"#,
    );
    let root = open::<NativeExt>(twice, &mut sources);
    let report = load(
        &content_spec(),
        &[&root],
        &LoadOptions::default(),
        &mut sources,
    )
    .expect_err("refused");
    assert!(matches!(
        patch_kind(&report),
        PatchErrorKind::DuplicateKeyAcrossFiles(_)
    ));
    assert_eq!(report.errors[0].pointer(), "/guard");

    let report = run(&[(
        "patches/data/npcs/docks.json",
        r#"{"$add": {"guard": {"name": "Guard", "faction": "watch"}}}"#,
    )])
    .expect_err("adding an id another file holds is refused");
    assert_eq!(
        patch_kind(&report),
        &PatchErrorKind::AddExisting { added_by: None },
        "the base already holds the id, in another file"
    );
    assert_eq!(report.errors[0].pointer(), "/$add/guard");
}

fn open_manifest(value: &Value) -> KitPackErrorKind {
    let mut sources = SourceMap::new();
    let src = MemorySource::new("m").with("mod.json", value.to_string());
    *open_pack::<NativeExt>(Arc::new(src), &mut sources)
        .expect_err("refused")
        .kind
}

fn valid_manifest() -> Value {
    serde_json::from_slice(&manifest("p", "overlay", &json!({}))).expect("json")
}

/// Defect 6: unknown descriptor fields were ignored, so typos were silent.
#[test]
fn defect_6_unknown_manifest_fields_are_rejected() {
    let mut m = valid_manifest();
    m["load_afterr"] = json!(["x"]);
    let KitPackErrorKind::Decode(DecodeErrorKind::UnknownField { field, .. }) = open_manifest(&m)
    else {
        panic!("unknown field expected")
    };
    assert_eq!(field, "load_afterr");

    let mut m = valid_manifest();
    m["game"] = json!({"native": {"eraa": "dusk"}});
    let KitPackErrorKind::Decode(DecodeErrorKind::UnknownField { field, .. }) = open_manifest(&m)
    else {
        panic!("unknown game field expected")
    };
    assert_eq!(field, "eraa");

    let mut m = valid_manifest();
    m["game"] = json!({"other-game": {}});
    assert!(matches!(
        open_manifest(&m),
        KitPackErrorKind::WrongGame { .. }
    ));
}

/// Defect 7: the descriptor's format version was optional and unchecked.
#[test]
fn defect_7_schema_version_is_required_and_checked() {
    let mut m = valid_manifest();
    m.as_object_mut().unwrap().remove("schema_version");
    assert!(matches!(
        open_manifest(&m),
        KitPackErrorKind::Decode(DecodeErrorKind::MissingField { .. })
    ));
    m["schema_version"] = json!(2);
    assert!(matches!(
        open_manifest(&m),
        KitPackErrorKind::UnsupportedSchemaVersion { .. }
    ));
}

#[test]
fn a_legacy_descriptor_is_named_not_guessed() {
    let mut sources = SourceMap::new();
    let legacy = MemorySource::new("old").with("pack.json", "{}");
    let error = open_pack::<NativeExt>(Arc::new(legacy), &mut sources).expect_err("refused");
    assert!(matches!(
        *error.kind,
        KitPackErrorKind::LegacyManifest { .. }
    ));
    let entries = kit_pack::discovery::discover_mods::<NativeExt>(
        Path::new("/nonexistent/mods"),
        &[],
        &mut sources,
    )
    .expect("a missing mods folder is empty");
    assert!(
        entries
            .iter()
            .all(|e| !matches!(e, DiscoveryEntry::Pack(_)))
    );
}
