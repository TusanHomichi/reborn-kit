//! End-to-end public-API consumer proof covering Phase 0 shared plumbing:
//! `PackCatalog` + `MigrationScan`, layer-first `resolve_candidates`, semantic
//! resource provenance (`classify_semantic_resources` / `classify_logical_asset`),
//! `stack_fingerprint`, and `kit-state` (`ModStateFile` + `PairedSlotPaths`).

use kit_pack::catalog::PackCatalog;
use kit_pack::content::ContentSpec;
use kit_pack::discovery::ScanPath;
use kit_pack::loader::{LoadOptions, SemanticClaim};
use kit_pack::manifest::{GameExt, PackId};
use kit_pack::num::FloatPolicy;
use kit_pack::provenance::ConflictKind;
use kit_pack::resolver::{ModEntry, PlanStatus};
use kit_pack::source::RelPath;
use kit_pack::ty::{DocSpec, Extras, Layout, PackSpec, StructTy, Ty};
use kit_settings::MigrationScan;
use kit_state::{
    CommitOutcome, ModStateFile, ModuleMigrator, PairedSlotPaths, StateKey, StateLimits,
    commit_paired, read_paired_readonly,
};
use serde::Deserialize;
use serde_json::json;
use std::collections::BTreeMap;
use std::fs;

#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct ConsumerExt {}

impl GameExt for ConsumerExt {
    const NAMESPACE: &'static str = "consumer";
}

fn spec() -> ContentSpec {
    let mut docs = BTreeMap::new();
    docs.insert(
        "world".to_owned(),
        DocSpec {
            root: Ty::Struct(StructTy::of(vec![])),
            floats: FloatPolicy::Disallow,
            layout: Layout::File,
            extras: Extras::Refuse,
        },
    );
    ContentSpec::builder(PackSpec {
        docs,
        budgets: Vec::new(),
    })
    .file("world", "world.json")
    .extra_dir("scripts")
    .build()
    .unwrap()
}

#[test]
fn shared_catalog_logical_assets_semantics_fingerprint_and_state_work_together() {
    let tmp = tempfile::tempdir().unwrap();
    let root_dir = tmp.path().join("base");
    let mods_dir = tmp.path().join("mods");
    let audio_mod = mods_dir.join("audio-mod");
    let story_mod = mods_dir.join("story-mod");
    fs::create_dir_all(root_dir.join("audio")).unwrap();
    fs::create_dir_all(audio_mod.join("assets/audio")).unwrap();
    fs::create_dir_all(story_mod.join("scripts")).unwrap();

    fs::write(
        root_dir.join("mod.json"),
        r#"{"schema_version":1,"id":"base","name":"Base","version":"1.0.0","kind":"base"}"#,
    )
    .unwrap();
    fs::write(root_dir.join("world.json"), "{}").unwrap();
    fs::write(root_dir.join("audio/theme.ogg"), b"base-ogg").unwrap();

    fs::write(
        audio_mod.join("mod.json"),
        r#"{"schema_version":1,"id":"audio-mod","name":"Audio","version":"1.0.0","kind":"overlay"}"#,
    )
    .unwrap();
    fs::write(audio_mod.join("assets/audio/theme.wav"), b"mod-wav").unwrap();

    fs::write(
        story_mod.join("mod.json"),
        r#"{"schema_version":1,"id":"story-mod","name":"Story","version":"1.0.0","kind":"overlay","load_after":["audio-mod"]}"#,
    )
    .unwrap();
    fs::write(story_mod.join("scripts/intro.script"), b"event 1").unwrap();

    let mut catalog = PackCatalog::<ConsumerExt>::scan_with_roots(
        &[ScanPath::Pack(root_dir)],
        &[ScanPath::Folder(mods_dir)],
        &[],
    );
    let scan = MigrationScan::from_catalog(&catalog);
    assert!(scan.gap().is_none());
    assert_eq!(scan.context().packs.len(), 3);

    let plan = catalog.plan(
        &[],
        None,
        &[
            ModEntry {
                id: PackId::new("audio-mod").unwrap(),
                enabled: true,
            },
            ModEntry {
                id: PackId::new("story-mod").unwrap(),
                enabled: true,
            },
        ],
    );
    assert_eq!(plan.status, PlanStatus::Ready);

    // Mount directly through `load_plan` using the catalog's own SourceMap!
    let content = catalog
        .load_plan(&spec(), &plan, &LoadOptions::default())
        .unwrap();

    // Layer-first candidate resolution picks audio-mod's .wav over base's .ogg.
    let ogg = RelPath::parse("audio/theme.ogg").unwrap();
    let wav = RelPath::parse("audio/theme.wav").unwrap();
    let winner = content.resolve_candidates(&[&ogg, &wav]).unwrap();
    assert_eq!(winner.pack.as_str(), "audio-mod");
    assert_eq!(winner.read().unwrap(), b"mod-wav");

    // Semantic claim classification over ordered layers.
    let claims = [
        SemanticClaim::from_bytes("event:intro", 1, "scripts/a.script", b"v1"),
        SemanticClaim::from_bytes("event:intro", 2, "scripts/intro.script", b"v2"),
    ];
    let sem = content.classify_semantic_resources(&claims);
    assert!(sem.is_ok());
    assert_eq!(sem.conflicts.len(), 1);
    assert_eq!(sem.conflicts[0].kind, ConflictKind::IntentionalOverride);
    assert_eq!(sem.winners["event:intro"].pack.as_str(), "story-mod");

    // Deterministic stack fingerprint.
    let fp = content.stack_fingerprint().unwrap();
    assert_eq!(fp.packs.len(), 3);
    assert_eq!(fp.sha256.len(), 64);

    // Persist paired primary save + versioned mod state sidecar with migration.
    let save_dir = tmp.path().join("saves");
    let slot = PairedSlotPaths::for_slot(&save_dir, "slot_1", "sav").unwrap();
    let limits = StateLimits::default();
    let story_id = PackId::new("story-mod").unwrap();
    let mut mod_state = ModStateFile::empty();
    mod_state.set_flag(&StateKey::new(&story_id, "chapter1_done").unwrap(), true);
    mod_state
        .set_module(story_id.clone(), 1, json!({"karma": 5}), &limits)
        .unwrap();

    assert_eq!(
        commit_paired(&slot, b"PRIMARY-SAVE-BYTES", Some(&mod_state), &limits).unwrap(),
        CommitOutcome::Committed
    );
    let view = read_paired_readonly(&slot, &limits).unwrap().unwrap();
    assert_eq!(view.primary_bytes, b"PRIMARY-SAVE-BYTES");
    let saved_mod = view.sidecar.unwrap();

    let migrator = ModuleMigrator::new(story_id.clone(), 2)
        .unwrap()
        .step(1, |mut v| {
            v["reputation"] = v["karma"].clone();
            Ok(v)
        })
        .unwrap();
    let migrated = migrator
        .migrate(saved_mod.module(&story_id).unwrap(), &limits)
        .unwrap();
    assert_eq!(migrated.schema_version, 2);
    assert_eq!(migrated.state["reputation"], json!(5));

    // Verify catalog's unified SourceMap holds both manifest and document files.
    let first_manifest = catalog.found()[0].pack.manifest_file;
    assert!(catalog.sources().file(first_manifest).is_some());
}
