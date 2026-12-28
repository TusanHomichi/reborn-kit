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
use kit_pack::source::{DirectorySource, MemorySource, RelPath};
use kit_pack::ty::{DocSpec, Extras, FieldDef, Layout, PackSpec, StructTy, Ty};
use serde::Deserialize;
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::sync::Arc;

#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct TestExt {
    #[serde(default)]
    entry_map: Option<u16>,
}

impl GameExt for TestExt {
    const NAMESPACE: &'static str = "test";
}

fn minimal_spec() -> ContentSpec {
    let mut docs = BTreeMap::new();
    docs.insert(
        "meta".to_owned(),
        DocSpec {
            root: Ty::Struct(StructTy::of(vec![(
                "hp",
                FieldDef::opt(Ty::Int { min: 1, max: 999 }),
            )])),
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
) -> OpenPack<TestExt> {
    let mut src = MemorySource::new("mem");
    src.insert("mod.json", manifest_json.as_bytes());
    for &(path, bytes) in files {
        src.insert(path, bytes);
    }
    open_pack::<TestExt>(Arc::new(src), sources).expect("valid mem pack")
}

fn manifest(id: &str, kind: &str, extra: &str) -> String {
    format!(
        r#"{{"schema_version":1,"id":"{id}","name":"{id}","version":"1.0.0","kind":"{kind}"{extra}}}"#
    )
}

#[test]
fn resolve_candidates_all_candidates_and_direct_children_work_layer_first() {
    let mut sources = SourceMap::new();
    let root = make_mem_pack(
        &manifest("base", "base", ""),
        &[
            ("meta.json", b"{}"),
            ("audio/bgm/title.ogg", b"root-ogg"),
            ("audio/bgm/title.wav", b"root-wav"),
            ("audio/root_sfx.wav", b"root-direct"),
            ("audio2/bgm/other.ogg", b"sibling-dir"),
        ],
        &mut sources,
    );
    let ov1 = make_mem_pack(
        &manifest("ov1", "overlay", ""),
        &[("assets/audio/bgm/title.wav", b"ov1-wav")],
        &mut sources,
    );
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

    let content_1 = load(&spec, &[&root, &ov1], &LoadOptions::default(), &mut sources).unwrap();
    let winner = content_1.resolve_candidates(&candidates).unwrap();
    assert_eq!(winner.pack.as_str(), "ov1");
    assert_eq!(winner.read().unwrap(), b"ov1-wav");

    let layers = content_1.resolve_candidate_layers(&candidates);
    assert_eq!(layers.len(), 2);
    assert_eq!(layers[0].pack.as_str(), "ov1");
    assert_eq!(layers[1].pack.as_str(), "base");
    assert_eq!(layers[1].read().unwrap(), b"root-ogg");

    // Prefix listing respects directory boundaries (`audio` != `audio2`),
    // while `assets_in_dir` lists only direct children.
    let audio_dir = RelPath::parse("audio").unwrap();
    let under_audio = content_1.assets_under(&audio_dir);
    assert_eq!(under_audio.len(), 3);
    assert!(
        under_audio
            .iter()
            .all(|(p, _)| p.as_str().starts_with("audio/"))
    );
    let direct_audio = content_1.assets_in_dir(&audio_dir);
    assert_eq!(direct_audio.len(), 1);
    assert_eq!(direct_audio[0].0.as_str(), "audio/root_sfx.wav");

    // `resolve_all_candidates` yields every (layer, candidate) pair in
    // (layer desc, candidate pref asc) order for decode-fallback callers.
    let content_2 = load(
        &spec,
        &[&root, &ov1, &ov2],
        &LoadOptions::default(),
        &mut sources,
    )
    .unwrap();
    let all: Vec<(&str, String)> = content_2
        .resolve_all_candidates(&candidates)
        .into_iter()
        .map(|a| (a.pack.as_str(), a.file.as_str().to_owned()))
        .collect();
    assert_eq!(
        all,
        vec![
            ("ov2", "assets/audio/bgm/title.ogg".to_owned()),
            ("ov2", "assets/audio/bgm/title.wav".to_owned()),
            ("ov1", "assets/audio/bgm/title.wav".to_owned()),
            ("base", "audio/bgm/title.ogg".to_owned()),
            ("base", "audio/bgm/title.wav".to_owned()),
        ]
    );
    assert_eq!(content_2.asset_layers(&wav).len(), 3);
}

#[test]
fn semantic_conflicts_report_winners_duplicates_and_invalid_layers() {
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

    // Logical asset conflict returns directly usable winning layer/pack/source.
    let ogg = RelPath::parse("audio/bgm/title.ogg").unwrap();
    let wav = RelPath::parse("audio/bgm/title.wav").unwrap();
    let logical = content
        .classify_logical_asset("audio:bgm/title", &[&ogg, &wav])
        .unwrap();
    assert!(!logical.is_ok());
    let win = logical.winners.get("audio:bgm/title").unwrap();
    assert_eq!(win.layer, 2);
    assert_eq!(win.pack.as_str(), "mod-b");
    assert_eq!(win.source, "assets/audio/bgm/title.wav");
    assert_eq!(logical.conflicts.len(), 1);
    assert_eq!(
        logical.conflicts[0].kind,
        ConflictKind::UnorderedFieldConflict
    );

    // Deferred claims + intra-pack duplicate + out-of-range layer error.
    let claims = vec![
        SemanticClaim::from_bytes("scene:0x0010", 2, "scenes/b.script", b"b-scene"),
        SemanticClaim::from_bytes("scene:0x0010", 1, "scenes/a.script", b"a-scene"),
        SemanticClaim::from_bytes("scene:0x0010", 3, "scenes/c.script", b"c-scene"),
        SemanticClaim::from_bytes("scene:0x0020", 1, "scenes/dup1.script", b"x"),
        SemanticClaim::from_bytes("scene:0x0020", 1, "scenes/dup2.script", b"y"),
        SemanticClaim::from_bytes("scene:stale", 99, "scenes/bad.script", b"z"),
    ];
    let res = content.classify_semantic_resources(&claims);
    let scene_win = res.winners.get("scene:0x0010").unwrap();
    assert_eq!(scene_win.claim_index, 2);
    assert_eq!(scene_win.layer, 3);
    assert_eq!(scene_win.pack.as_str(), "mod-c");
    assert_eq!(res.duplicates.len(), 1);
    assert!(res.errors.iter().any(|e| matches!(
        e.kind.as_ref(),
        KitPackErrorKind::InvalidSemanticLayer {
            layer: 99,
            layer_count: 4,
            ..
        }
    )));
    assert!(
        res.errors
            .iter()
            .any(|e| matches!(e.kind.as_ref(), KitPackErrorKind::SemanticDuplicate(_)))
    );
    assert_eq!(res.conflicts.len(), 2);
    assert_eq!(res.conflicts[0].kind, ConflictKind::UnorderedFieldConflict);
    assert_eq!(res.conflicts[1].kind, ConflictKind::IntentionalOverride);
}

#[test]
fn stack_fingerprint_captures_manifest_changes_and_ignores_rejected_reloads() {
    let tmp = tempfile::tempdir().unwrap();
    let base_dir = tmp.path().join("base");
    let ov1_dir = tmp.path().join("ov1");
    let ov2_dir = tmp.path().join("ov2");
    fs::create_dir_all(&base_dir).unwrap();
    fs::create_dir_all(ov1_dir.join("patches")).unwrap();
    fs::create_dir_all(&ov2_dir).unwrap();

    fs::write(base_dir.join("mod.json"), manifest("base", "base", "")).unwrap();
    fs::write(base_dir.join("meta.json"), r#"{"hp": 100}"#).unwrap();
    fs::write(
        ov1_dir.join("mod.json"),
        manifest("ov1", "overlay", r#","game":{"test":{"entry_map":1}}"#),
    )
    .unwrap();
    fs::write(ov1_dir.join("patches/meta.json"), r#"{"hp": 200}"#).unwrap();
    fs::write(
        ov2_dir.join("mod.json"),
        manifest("ov1", "overlay", r#","game":{"test":{"entry_map":2}}"#),
    )
    .unwrap();

    let spec = minimal_spec();
    let mut s1 = SourceMap::new();
    let root = open_pack::<TestExt>(Arc::new(DirectorySource::new(&base_dir)), &mut s1).unwrap();
    let ov_map1 = open_pack::<TestExt>(Arc::new(DirectorySource::new(&ov1_dir)), &mut s1).unwrap();
    let ov_map2 = open_pack::<TestExt>(Arc::new(DirectorySource::new(&ov2_dir)), &mut s1).unwrap();

    assert_eq!(ov_map1.manifest.game.entry_map, Some(1));
    assert_eq!(ov_map2.manifest.game.entry_map, Some(2));
    let mut content = load(&spec, &[&root, &ov_map1], &LoadOptions::default(), &mut s1).unwrap();
    let fp_initial = content.stack_fingerprint().unwrap();

    // Manifest-only change (entry_map 1 vs 2) produces a different digest.
    let empty_ov1 = make_mem_pack(
        &manifest("ov", "overlay", r#","game":{"test":{"entry_map":1}}"#),
        &[],
        &mut s1,
    );
    let empty_ov2 = make_mem_pack(
        &manifest("ov", "overlay", r#","game":{"test":{"entry_map":2}}"#),
        &[],
        &mut s1,
    );
    let c_ext1 = load(
        &spec,
        &[&root, &empty_ov1],
        &LoadOptions::default(),
        &mut s1,
    )
    .unwrap();
    let c_ext2 = load(
        &spec,
        &[&root, &empty_ov2],
        &LoadOptions::default(),
        &mut s1,
    )
    .unwrap();
    assert_ne!(
        c_ext1.stack_fingerprint().unwrap().sha256,
        c_ext2.stack_fingerprint().unwrap().sha256
    );
    let _ = ov_map2;

    // Write an INVALID edit on disk (hp out of range) and attempt reload:
    // reload fails, and stack_fingerprint MUST stay identical to fp_initial!
    fs::write(ov1_dir.join("patches/meta.json"), r#"{"hp": 99999}"#).unwrap();
    let patch_path = RelPath::parse("patches/meta.json").unwrap();
    let ov_id = PackId::new("ov1").unwrap();
    assert!(content.reload(&ov_id, &patch_path, &mut s1).is_err());
    assert_eq!(content.stack_fingerprint().unwrap(), fp_initial);

    // Now write a VALID edit and reload: fingerprint updates and matches a
    // brand-new mount of the edited files!
    fs::write(ov1_dir.join("patches/meta.json"), r#"{"hp": 300}"#).unwrap();
    content.reload(&ov_id, &patch_path, &mut s1).unwrap();
    let fp_reloaded = content.stack_fingerprint().unwrap();
    assert_ne!(fp_reloaded.sha256, fp_initial.sha256);

    let mut s_fresh = SourceMap::new();
    let fresh_root =
        open_pack::<TestExt>(Arc::new(DirectorySource::new(&base_dir)), &mut s_fresh).unwrap();
    let fresh_ov =
        open_pack::<TestExt>(Arc::new(DirectorySource::new(&ov1_dir)), &mut s_fresh).unwrap();
    let fresh = load(
        &spec,
        &[&fresh_root, &fresh_ov],
        &LoadOptions::default(),
        &mut s_fresh,
    )
    .unwrap();
    assert_eq!(fp_reloaded, fresh.stack_fingerprint().unwrap());
}

#[test]
fn pack_catalog_prevents_root_impersonation_and_mounts_with_own_source_map() {
    let tmp = tempfile::tempdir().unwrap();
    let base_dir = tmp.path().join("base");
    let mods_dir = tmp.path().join("mods");
    let ov_dir = mods_dir.join("ov");
    let impersonator_dir = mods_dir.join("fake-sandbox");
    fs::create_dir_all(&base_dir).unwrap();
    fs::create_dir_all(&ov_dir).unwrap();
    fs::create_dir_all(&impersonator_dir).unwrap();

    fs::write(base_dir.join("mod.json"), manifest("base", "base", "")).unwrap();
    fs::write(base_dir.join("meta.json"), "{}").unwrap();
    fs::write(ov_dir.join("mod.json"), manifest("ov", "overlay", "")).unwrap();
    // A mod dropped into mods/ claiming `"kind": "sandbox"` and id `"sandbox"`
    // MUST NOT be promoted to a trusted root or suppress reserved root checks!
    fs::write(
        impersonator_dir.join("mod.json"),
        manifest("sandbox", "sandbox", ""),
    )
    .unwrap();

    let reserved = vec![ModInfo {
        id: PackId::new("sandbox").unwrap(),
        version: semver::Version::new(1, 0, 0),
        kind: PackKind::Sandbox,
        relations: Default::default(),
        source: "built-in sandbox".to_owned(),
    }];

    // Fixed installed root (PSIV model) keeps all mods/ entries as candidates.
    let fixed_cat = PackCatalog::<TestExt>::open_with_fixed_root(
        &base_dir,
        &[ScanPath::Folder(mods_dir.clone())],
        &[],
    )
    .unwrap();
    let blocked = fixed_cat.plan(&reserved, None, &[]);
    assert_eq!(blocked.status, PlanStatus::Blocked);
    assert!(
        blocked
            .errors
            .iter()
            .any(|e| matches!(e, PlanError::DuplicateId { id, .. } if id.as_str() == "sandbox"))
    );

    // `scan_with_roots` likewise refuses root-kind impersonation from mod_places.
    let split_cat = PackCatalog::<TestExt>::scan_with_roots(
        &[ScanPath::Pack(base_dir.clone())],
        &[ScanPath::Folder(mods_dir.clone())],
        &[],
    );
    let blocked2 = split_cat.plan(&reserved, None, &[]);
    assert_eq!(blocked2.status, PlanStatus::Blocked);

    // Clean catalog mounts directly through `load_plan` using its own SourceMap.
    fs::remove_dir_all(&impersonator_dir).unwrap();
    let mut clean_cat =
        PackCatalog::<TestExt>::open_with_fixed_root(&base_dir, &[ScanPath::Folder(mods_dir)], &[])
            .unwrap();
    assert_eq!(
        clean_cat.found()[0].path.as_deref(),
        Some(base_dir.as_path())
    );
    let ready = clean_cat.plan(
        &reserved,
        None,
        &[ModEntry {
            id: PackId::new("ov").unwrap(),
            enabled: true,
        }],
    );
    assert_eq!(ready.status, PlanStatus::Ready);
    let content = clean_cat
        .load_plan(&minimal_spec(), &ready, &LoadOptions::default())
        .unwrap();
    assert_eq!(content.layer_count(), 2);

    // Explicit ordered directories (`open_dirs` + `plan_in_order`).
    let ordered = PackCatalog::<TestExt>::open_dirs([&base_dir, &ov_dir]).unwrap();
    let ordered_plan = ordered.plan_in_order(&[]);
    assert_eq!(ordered_plan.status, PlanStatus::Ready);
    let ids: BTreeSet<_> = ordered
        .packs_for_plan(&ordered_plan)
        .unwrap()
        .into_iter()
        .map(|p| p.manifest.id.as_str())
        .collect();
    assert_eq!(ids, BTreeSet::from(["base", "ov"]));

    // Installed total-conversion root works cleanly in fixed-root mode.
    let tc_dir = tmp.path().join("tc");
    fs::create_dir_all(&tc_dir).unwrap();
    fs::write(
        tc_dir.join("mod.json"),
        manifest("my-tc", "total_conversion", ""),
    )
    .unwrap();
    fs::write(tc_dir.join("meta.json"), "{}").unwrap();
    let mut tc_cat = PackCatalog::<TestExt>::open_with_fixed_root(&tc_dir, &[], &[]).unwrap();
    let tc_plan = tc_cat.plan(&[], None, &[]);
    assert_eq!(tc_plan.status, PlanStatus::Ready);
    let tc_content = tc_cat
        .load_plan(&minimal_spec(), &tc_plan, &LoadOptions::default())
        .unwrap();
    assert_eq!(tc_content.layer_id(0).unwrap().as_str(), "my-tc");

    let _manifest_check: Option<PackManifest<TestExt>> = None;
}
