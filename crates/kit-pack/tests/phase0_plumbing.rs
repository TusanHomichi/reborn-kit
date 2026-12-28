//! Tests for logical asset candidate resolution, semantic resource provenance
//! and conflict classification, stack fingerprinting, and `PackCatalog`.

use kit_diag::SourceMap;
use kit_pack::catalog::PackCatalog;
use kit_pack::content::ContentSpec;
use kit_pack::discovery::{OpenPack, ScanPath, open_pack};
use kit_pack::loader::{LoadOptions, SemanticClaim, load};
use kit_pack::manifest::{GameExt, PackId, PackKind, PackManifest};
use kit_pack::num::FloatPolicy;
use kit_pack::provenance::ConflictKind;
use kit_pack::report::KitPackErrorKind;
use kit_pack::resolver::{ModEntry, ModInfo, PlanError, PlanStatus};
use kit_pack::source::{MemorySource, RelPath};
use kit_pack::ty::{DocSpec, Extras, Layout, PackSpec, StructTy, Ty};
use serde::Deserialize;
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::sync::Arc;

#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct EmptyExt {}

impl GameExt for EmptyExt {
    const NAMESPACE: &'static str = "test";
}

fn minimal_spec() -> ContentSpec {
    let mut docs = BTreeMap::new();
    docs.insert(
        "meta".to_owned(),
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
    .file("meta", "meta.json")
    .build()
    .expect("valid spec")
}

fn make_mem_pack(
    manifest_json: &str,
    files: &[(&str, &[u8])],
    sources: &mut SourceMap,
) -> OpenPack<EmptyExt> {
    let mut src = MemorySource::new("mem");
    src.insert("mod.json", manifest_json.as_bytes());
    for &(path, bytes) in files {
        src.insert(path, bytes);
    }
    open_pack::<EmptyExt>(Arc::new(src), sources).expect("valid mem pack")
}

fn manifest(id: &str, kind: &str, extra: &str) -> String {
    format!(
        r#"{{"schema_version":1,"id":"{id}","name":"{id}","version":"1.0.0","kind":"{kind}"{extra}}}"#
    )
}

#[test]
fn resolve_candidates_prefers_higher_layer_before_extension_order() {
    let mut sources = SourceMap::new();
    let root = make_mem_pack(
        &manifest("base", "base", ""),
        &[
            ("meta.json", b"{}"),
            ("audio/bgm/title.ogg", b"root-ogg"),
            ("audio/bgm/title.wav", b"root-wav"),
            ("audio2/bgm/other.ogg", b"sibling-dir"),
        ],
        &mut sources,
    );
    // Overlay 1 replaces only .wav; even though caller prefers .ogg over .wav,
    // overlay 1 is a higher layer so its .wav must beat root's .ogg.
    let ov1 = make_mem_pack(
        &manifest("ov1", "overlay", ""),
        &[("assets/audio/bgm/title.wav", b"ov1-wav")],
        &mut sources,
    );
    // Overlay 2 (ordered after ov1) supplies both .ogg and .wav; within layer 2
    // caller's .ogg preference wins.
    let ov2 = make_mem_pack(
        &manifest("ov2", "overlay", r#","load_after":["ov1"]"#),
        &[
            ("assets/audio/bgm/title.ogg", b"ov2-ogg"),
            ("assets/audio/bgm/title.wav", b"ov2-wav"),
        ],
        &mut sources,
    );

    let spec = minimal_spec();
    let ogg = RelPath::parse("audio/bgm/title.ogg").unwrap();
    let wav = RelPath::parse("audio/bgm/title.wav").unwrap();
    let candidates = [&ogg, &wav];

    // Root + ov1: ov1's .wav wins over root's .ogg (layer-first).
    let content_1 = load(&spec, &[&root, &ov1], &LoadOptions::default(), &mut sources).unwrap();
    let winner = content_1.resolve_candidates(&candidates).unwrap();
    assert_eq!(winner.pack.as_str(), "ov1");
    assert_eq!(winner.read().unwrap(), b"ov1-wav");

    let layers = content_1.resolve_candidate_layers(&candidates);
    assert_eq!(layers.len(), 2);
    assert_eq!(layers[0].pack.as_str(), "ov1");
    assert_eq!(layers[0].read().unwrap(), b"ov1-wav");
    assert_eq!(layers[1].pack.as_str(), "base");
    assert_eq!(layers[1].read().unwrap(), b"root-ogg");

    // Prefix listing respects directory boundaries (`audio` != `audio2`).
    let under_audio = content_1.assets_under(&RelPath::parse("audio").unwrap());
    assert_eq!(under_audio.len(), 2);
    assert!(
        under_audio
            .iter()
            .all(|(p, _)| p.as_str().starts_with("audio/"))
    );

    // Root + ov1 + ov2: ov2's .ogg wins over ov2's .wav and ov1's .wav.
    let content_2 = load(
        &spec,
        &[&root, &ov1, &ov2],
        &LoadOptions::default(),
        &mut sources,
    )
    .unwrap();
    let winner2 = content_2.resolve_candidates(&candidates).unwrap();
    assert_eq!(winner2.pack.as_str(), "ov2");
    assert_eq!(winner2.read().unwrap(), b"ov2-ogg");
    assert_eq!(content_2.asset_layers(&wav).len(), 3);
}

#[test]
fn semantic_conflicts_detect_unordered_logical_assets_and_deferred_claims() {
    let mut sources = SourceMap::new();
    let root = make_mem_pack(
        &manifest("base", "base", ""),
        &[("meta.json", b"{}")],
        &mut sources,
    );
    let mod_a = make_mem_pack(
        &manifest("mod-a", "overlay", ""),
        &[("assets/audio/bgm/title.ogg", b"theme-a")],
        &mut sources,
    );
    let mod_b = make_mem_pack(
        &manifest("mod-b", "overlay", ""),
        &[("assets/audio/bgm/title.wav", b"theme-b")],
        &mut sources,
    );
    let mod_c = make_mem_pack(
        &manifest("mod-c", "overlay", r#","load_after":["mod-b"]"#),
        &[],
        &mut sources,
    );

    let spec = minimal_spec();
    let content = load(
        &spec,
        &[&root, &mod_a, &mod_b, &mod_c],
        &LoadOptions::default(),
        &mut sources,
    )
    .unwrap();

    // Logical asset conflict: mod-a supplies .ogg, mod-b supplies .wav, neither
    // orders after the other -> unordered conflict!
    let ogg = RelPath::parse("audio/bgm/title.ogg").unwrap();
    let wav = RelPath::parse("audio/bgm/title.wav").unwrap();
    let logical = content
        .classify_logical_asset("audio:bgm/title", &[&ogg, &wav])
        .unwrap();
    assert!(!logical.is_ok());
    assert_eq!(logical.conflicts.len(), 1);
    assert_eq!(
        logical.conflicts[0].kind,
        ConflictKind::UnorderedFieldConflict
    );
    assert_eq!(logical.conflicts[0].earlier.as_str(), "mod-a");
    assert_eq!(logical.conflicts[0].later.as_str(), "mod-b");

    // Deferred compilation order test: submit layer 2 claim BEFORE layer 1
    // claim, plus an ordered layer 3 override, plus an intra-pack duplicate.
    let claims = vec![
        SemanticClaim::from_bytes("scene:0x0010", 2, "scenes/b.script", b"b-scene"),
        SemanticClaim::from_bytes("scene:0x0010", 1, "scenes/a.script", b"a-scene"),
        SemanticClaim::from_bytes("scene:0x0010", 3, "scenes/c.script", b"c-scene"),
        SemanticClaim::from_bytes("scene:0x0020", 1, "scenes/dup1.script", b"x"),
        SemanticClaim::from_bytes("scene:0x0020", 1, "scenes/dup2.script", b"y"),
    ];
    let res = content.classify_semantic_resources(&claims);
    assert_eq!(res.winners.get("scene:0x0010"), Some(&2)); // layer 3 wins
    assert_eq!(res.duplicates.len(), 1);
    assert_eq!(res.duplicates[0].pack.as_str(), "mod-a");
    assert!(
        res.errors
            .iter()
            .any(|e| matches!(e.kind.as_ref(), KitPackErrorKind::SemanticDuplicate(_)))
    );
    // Pair (1, 2) is unordered -> error; pair (2, 3) is ordered -> IntentionalOverride!
    assert_eq!(res.conflicts.len(), 2);
    assert_eq!(res.conflicts[0].kind, ConflictKind::UnorderedFieldConflict);
    assert_eq!(res.conflicts[1].kind, ConflictKind::IntentionalOverride);
}

#[test]
fn stack_fingerprint_is_deterministic_and_sensitive_to_content_changes() {
    let mut sources = SourceMap::new();
    let root = make_mem_pack(
        &manifest("base", "base", ""),
        &[("meta.json", b"{}"), ("art/hero.png", b"v1")],
        &mut sources,
    );
    let ov_a = make_mem_pack(
        &manifest("ov", "overlay", ""),
        &[("assets/art/hero.png", b"v2")],
        &mut sources,
    );
    let ov_b = make_mem_pack(
        &manifest("ov", "overlay", ""),
        &[("assets/art/hero.png", b"v3")],
        &mut sources,
    );

    let spec = minimal_spec();
    let c1 = load(
        &spec,
        &[&root, &ov_a],
        &LoadOptions::default(),
        &mut sources,
    )
    .unwrap();
    let c2 = load(
        &spec,
        &[&root, &ov_a],
        &LoadOptions::default(),
        &mut sources,
    )
    .unwrap();
    let c3 = load(
        &spec,
        &[&root, &ov_b],
        &LoadOptions::default(),
        &mut sources,
    )
    .unwrap();

    let fp1 = c1.stack_fingerprint().unwrap();
    let fp2 = c2.stack_fingerprint().unwrap();
    let fp3 = c3.stack_fingerprint().unwrap();
    assert_eq!(fp1, fp2);
    assert_ne!(fp1.sha256, fp3.sha256);
    assert_eq!(fp1.packs.len(), 2);
    assert_eq!(fp1.packs[0].id.as_str(), "base");
    assert_eq!(fp1.packs[1].id.as_str(), "ov");
    assert_eq!(fp1.sha256.len(), 64);
}

#[test]
fn pack_catalog_scans_reserves_roots_and_collects_ready_packs() {
    let tmp = tempfile::tempdir().unwrap();
    let base_dir = tmp.path().join("base");
    let mods_dir = tmp.path().join("mods");
    let ov_dir = mods_dir.join("ov");
    let hijack_dir = mods_dir.join("sandbox-hijack");
    fs::create_dir_all(&base_dir).unwrap();
    fs::create_dir_all(&ov_dir).unwrap();
    fs::create_dir_all(&hijack_dir).unwrap();

    fs::write(base_dir.join("mod.json"), manifest("base", "base", "")).unwrap();
    fs::write(base_dir.join("meta.json"), "{}").unwrap();
    fs::write(ov_dir.join("mod.json"), manifest("ov", "overlay", "")).unwrap();
    fs::write(
        hijack_dir.join("mod.json"),
        manifest("sandbox", "overlay", ""),
    )
    .unwrap();

    let places = vec![
        ScanPath::Pack(base_dir.clone()),
        ScanPath::Folder(mods_dir.clone()),
    ];
    let catalog = PackCatalog::<EmptyExt>::scan(&places, &[]);
    assert!(catalog.incomplete().is_none());
    assert_eq!(catalog.found().len(), 3);
    assert_eq!(
        catalog
            .default_root(None)
            .unwrap()
            .pack
            .manifest
            .id
            .as_str(),
        "base"
    );

    // Without reserving "sandbox", plan with only "ov" enabled succeeds.
    let ready = catalog.plan(
        &[],
        None,
        &[
            ModEntry {
                id: PackId::new("ov").unwrap(),
                enabled: true,
            },
            ModEntry {
                id: PackId::new("sandbox").unwrap(),
                enabled: false,
            },
        ],
    );
    assert_eq!(ready.status, PlanStatus::Ready);
    let mounted_packs = catalog.packs_for_plan(&ready).unwrap();
    assert_eq!(mounted_packs.len(), 2);
    assert_eq!(mounted_packs[0].manifest.id.as_str(), "base");
    assert_eq!(mounted_packs[1].manifest.id.as_str(), "ov");

    // Reserving shipped root "sandbox" catches the overlay attempting to reuse it.
    let reserved = vec![ModInfo {
        id: PackId::new("sandbox").unwrap(),
        version: semver::Version::new(1, 0, 0),
        kind: PackKind::Sandbox,
        relations: Default::default(),
        source: "built-in sandbox".to_owned(),
    }];
    let blocked = catalog.plan(&reserved, None, &[]);
    assert_eq!(blocked.status, PlanStatus::Blocked);
    assert!(
        blocked
            .errors
            .iter()
            .any(|e| matches!(e, PlanError::DuplicateId { id, .. } if id.as_str() == "sandbox"))
    );

    // Explicit ordered directories (`open_dirs` + `plan_in_order`).
    let ordered = PackCatalog::<EmptyExt>::open_dirs([&base_dir, &ov_dir]).unwrap();
    let ordered_plan = ordered.plan_in_order(&[]);
    assert_eq!(ordered_plan.status, PlanStatus::Ready);
    let ids: BTreeSet<_> = ordered
        .packs_for_plan(&ordered_plan)
        .unwrap()
        .into_iter()
        .map(|p| p.manifest.id.as_str())
        .collect();
    assert_eq!(ids, BTreeSet::from(["base", "ov"]));

    // Verify `PackManifest` compiles cleanly via re-export sanity check.
    let _manifest_check: Option<PackManifest<EmptyExt>> = None;
}
