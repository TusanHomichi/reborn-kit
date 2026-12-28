//! Tests for logical asset candidate resolution, semantic resource provenance
//! and conflict classification, stack fingerprinting, and `PackCatalog`.

use kit_diag::SourceMap;
use kit_pack::catalog::PackCatalog;
use kit_pack::content::ContentSpec;
use kit_pack::discovery::{OpenPack, ScanPath, open_pack};
use kit_pack::loader::{LoadOptions, Reloaded, SemanticClaim, load, load_checked};
use kit_pack::manifest::{GameExt, PackId, PackKind, PackManifest};
use kit_pack::num::FloatPolicy;
use kit_pack::provenance::ConflictKind;
use kit_pack::report::KitPackErrorKind;
use kit_pack::resolver::{ModEntry, ModInfo, PlanError, PlanStatus};
use kit_pack::source::{
    ContainerFormat, DirectorySource, MemorySource, PackSource, RelPath, SourceError,
};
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

#[test]
fn fingerprint_handles_assets_bom_released_sources_and_pending_lazy_reload() {
    let tmp = tempfile::tempdir().unwrap();
    let base_dir = tmp.path().join("base");
    fs::create_dir_all(base_dir.join("art")).unwrap();
    fs::write(base_dir.join("mod.json"), manifest("base", "base", "")).unwrap();
    fs::write(base_dir.join("meta.json"), r#"{"hp": 10}"#).unwrap();
    // BOM-prefixed lazy document.
    fs::write(base_dir.join("lazy.json"), "\u{FEFF}{\"hp\": 20}").unwrap();
    fs::write(base_dir.join("art/hero.png"), b"v1").unwrap();

    let mut docs = BTreeMap::new();
    let doc_spec = || DocSpec {
        root: Ty::Struct(StructTy::of(vec![(
            "hp",
            FieldDef::opt(Ty::Int { min: 1, max: 999 }),
        )])),
        floats: FloatPolicy::Disallow,
        layout: Layout::File,
        extras: Extras::Refuse,
    };
    docs.insert("meta".to_owned(), doc_spec());
    docs.insert("lazy".to_owned(), doc_spec());
    let spec = ContentSpec::builder(PackSpec {
        docs,
        budgets: Vec::new(),
    })
    .file("meta", "meta.json")
    .file("lazy", "lazy.json")
    .lazy("lazy")
    .build()
    .unwrap();

    let mut sources = SourceMap::new();
    let root =
        open_pack::<TestExt>(Arc::new(DirectorySource::new(&base_dir)), &mut sources).unwrap();
    let mut content = load(&spec, &[&root], &LoadOptions::default(), &mut sources).unwrap();
    let fp_before_compose = content.stack_fingerprint().unwrap();

    // Composing a BOM-prefixed lazy document MUST NOT change its fingerprint!
    let _ = content.doc("lazy", &mut sources).unwrap();
    assert_eq!(content.stack_fingerprint().unwrap(), fp_before_compose);

    // Releasing diagnostic text from SourceMap MUST NOT affect fingerprint.
    sources.release_text(root.manifest_file);
    assert_eq!(content.stack_fingerprint().unwrap(), fp_before_compose);

    // Asset-only change changes fingerprint.
    fs::write(base_dir.join("art/hero.png"), b"v2").unwrap();
    assert_ne!(
        content.stack_fingerprint().unwrap().sha256,
        fp_before_compose.sha256
    );

    // `load_checked` caches lazy base digest; reloading that base before
    // `doc()` returns `Pending` and MUST invalidate the stale digest!
    let mut s2 = SourceMap::new();
    let root2 = open_pack::<TestExt>(Arc::new(DirectorySource::new(&base_dir)), &mut s2).unwrap();
    let mut checked = load_checked(&spec, &[&root2], &LoadOptions::default(), &mut s2).unwrap();
    let fp_checked_v1 = checked.stack_fingerprint().unwrap();
    fs::write(base_dir.join("lazy.json"), r#"{"hp": 30}"#).unwrap();
    let reloaded = checked
        .reload(
            &PackId::new("base").unwrap(),
            &RelPath::parse("lazy.json").unwrap(),
            &mut s2,
        )
        .unwrap();
    assert_eq!(reloaded, Reloaded::Pending("lazy".to_owned()));
    assert_ne!(
        checked.stack_fingerprint().unwrap().sha256,
        fp_checked_v1.sha256
    );
}

#[test]
fn catalog_rejects_stale_untrusted_root_plans_keeps_tc_candidate_and_preserves_archive_path() {
    let tmp = tempfile::tempdir().unwrap();
    let root_dir = tmp.path().join("roots");
    let base_dir = root_dir.join("base");
    let tc_dir = root_dir.join("tc");
    let mods_dir = tmp.path().join("mods");
    fs::create_dir_all(&base_dir).unwrap();
    fs::create_dir_all(&tc_dir).unwrap();
    fs::create_dir_all(&mods_dir).unwrap();

    fs::write(base_dir.join("mod.json"), manifest("base", "base", "")).unwrap();
    fs::write(base_dir.join("meta.json"), "{}").unwrap();
    fs::write(
        tc_dir.join("mod.json"),
        manifest("tc", "total_conversion", ""),
    )
    .unwrap();
    fs::write(tc_dir.join("meta.json"), "{}").unwrap();

    // `scan_with_roots` keeps TotalConversion as a disabled candidate (not
    // promoted to a trusted default root), even when no base/sandbox exists!
    let tc_only_cat =
        PackCatalog::<TestExt>::scan_with_roots(&[ScanPath::Pack(tc_dir.clone())], &[], &[]);
    assert!(!tc_only_cat.found()[0].is_trusted_root());
    let tc_only_plan = tc_only_cat.plan(&[], None, &[]);
    assert_eq!(tc_only_plan.status, PlanStatus::Blocked);
    assert!(
        tc_only_plan
            .rows
            .iter()
            .any(|r| r.id.as_ref().map(PackId::as_str) == Some("tc") && !r.enabled)
    );

    let cat1 = PackCatalog::<TestExt>::scan_with_roots(
        &[ScanPath::Folder(root_dir.clone())],
        &[ScanPath::Folder(mods_dir.clone())],
        &[],
    );
    let plan1 = cat1.plan(&[], None, &[]);
    assert_eq!(plan1.status, PlanStatus::Ready);
    assert_eq!(plan1.load_order, vec![PackId::new("base").unwrap()]);

    // Now remove the trusted `base` root and drop a fake `base` inside `mods/`
    // (both as `base` AND as an untrusted `total_conversion` sharing id `base`):
    // replaying the stale Ready plan from `cat1` MUST fail in BOTH `load_plan`
    // and `check_plan`!
    fs::remove_dir_all(&base_dir).unwrap();
    let fake_base = mods_dir.join("fake-base");
    fs::create_dir_all(&fake_base).unwrap();
    fs::write(fake_base.join("mod.json"), manifest("base", "base", "")).unwrap();
    fs::write(fake_base.join("meta.json"), "{}").unwrap();

    let mut cat2 = PackCatalog::<TestExt>::scan_with_roots(
        &[ScanPath::Folder(root_dir.clone())],
        &[ScanPath::Folder(mods_dir.clone())],
        &[],
    );
    assert!(cat2.packs_for_plan(&plan1).is_none());
    assert!(
        cat2.load_plan(&minimal_spec(), &plan1, &LoadOptions::default())
            .is_err()
    );
    assert!(
        cat2.check_plan(&minimal_spec(), &plan1, &LoadOptions::default())
            .is_err()
    );

    // Replace fake `base` with an untrusted `total_conversion` claiming id `base`:
    // stale `plan1` (which expected a `Base` root, never enabling a TC) MUST fail!
    fs::write(
        fake_base.join("mod.json"),
        manifest("base", "total_conversion", ""),
    )
    .unwrap();
    let mut cat3 = PackCatalog::<TestExt>::scan_with_roots(
        &[ScanPath::Folder(root_dir)],
        &[ScanPath::Folder(mods_dir.clone())],
        &[],
    );
    assert!(cat3.packs_for_plan(&plan1).is_none());
    assert!(
        cat3.load_plan(&minimal_spec(), &plan1, &LoadOptions::default())
            .is_err()
    );
    assert!(
        cat3.check_plan(&minimal_spec(), &plan1, &LoadOptions::default())
            .is_err()
    );

    // Explicitly enabling that TC in a fresh plan DOES mount cleanly!
    let tc_enabled_plan = cat3.plan(
        &[],
        None,
        &[ModEntry {
            id: PackId::new("base").unwrap(),
            enabled: true,
        }],
    );
    assert_eq!(tc_enabled_plan.status, PlanStatus::Ready);
    assert!(
        cat3.load_plan(&minimal_spec(), &tc_enabled_plan, &LoadOptions::default())
            .is_ok()
    );

    // Container format backed by `MemorySource` still preserves archive PathBuf!
    struct FakeZip;
    impl ContainerFormat for FakeZip {
        fn claims(&self, file_name: &str) -> bool {
            file_name.ends_with(".fakepack")
        }
        fn open_file(
            &self,
            path: &std::path::Path,
            _file: fs::File,
        ) -> Result<Box<dyn PackSource>, SourceError> {
            let mut mem = MemorySource::new(format!("archive:{}", path.display()));
            mem.insert("mod.json", manifest("zipped", "overlay", "").into_bytes());
            Ok(Box::new(mem))
        }
    }
    let archive_path = mods_dir.join("my_mod.fakepack");
    fs::write(&archive_path, b"dummy").unwrap();
    let archive_cat =
        PackCatalog::<TestExt>::scan(&[ScanPath::Pack(archive_path.clone())], &[&FakeZip]);
    assert_eq!(archive_cat.found().len(), 1);
    assert_eq!(
        archive_cat.found()[0].path.as_deref(),
        Some(archive_path.as_path())
    );
}

#[test]
fn open_dirs_handles_total_conversion_order_multiple_tcs_and_selectable_roots() {
    let tmp = tempfile::tempdir().unwrap();
    let base = tmp.path().join("base");
    let sandbox = tmp.path().join("sandbox");
    let tc1 = tmp.path().join("tc1");
    let tc2 = tmp.path().join("tc2");
    for (dir, id, kind) in [
        (&base, "base", "base"),
        (&sandbox, "sandbox", "sandbox"),
        (&tc1, "tc1", "total_conversion"),
        (&tc2, "tc2", "total_conversion"),
    ] {
        fs::create_dir_all(dir).unwrap();
        fs::write(dir.join("mod.json"), manifest(id, kind, "")).unwrap();
        fs::write(dir.join("meta.json"), "{}").unwrap();
    }

    // Both orders `[sandbox, tc1]` and `[tc1, sandbox]` resolve ready with tc1 replacing sandbox.
    for order in [[&sandbox, &tc1], [&tc1, &sandbox]] {
        let mut cat = PackCatalog::<TestExt>::open_dirs(order).unwrap();
        let plan = cat.plan_in_order(&[]);
        assert_eq!(plan.status, PlanStatus::Ready, "{plan:?}");
        assert_eq!(
            plan.load_order,
            vec![PackId::new("tc1").unwrap()],
            "{plan:?}"
        );
        assert!(
            cat.load_plan(&minimal_spec(), &plan, &LoadOptions::default())
                .is_ok()
        );
    }

    // Standalone total conversion resolves ready.
    let mut standalone = PackCatalog::<TestExt>::open_dirs([&tc1]).unwrap();
    let plan = standalone.plan_in_order(&[]);
    assert_eq!(plan.status, PlanStatus::Ready);
    assert!(
        standalone
            .load_plan(&minimal_spec(), &plan, &LoadOptions::default())
            .is_ok()
    );

    // Two distinct total conversions are blocked with MultipleTotalConversions.
    let two_tcs = PackCatalog::<TestExt>::open_dirs([&tc1, &tc2]).unwrap();
    let plan = two_tcs.plan_in_order(&[]);
    assert_eq!(plan.status, PlanStatus::Blocked);
    assert!(
        plan.errors.iter().any(|e| matches!(
            e,
            kit_pack::resolver::PlanError::MultipleTotalConversions { .. }
        )),
        "expected MultipleTotalConversions, got {plan:?}"
    );

    // Explicit `open_dirs([sandbox, base])` allows selecting either via `plan`,
    // while `plan_in_order` treats `sandbox` as the first root and refuses `base`.
    let both_roots = PackCatalog::<TestExt>::open_dirs([&sandbox, &base]).unwrap();
    let select_base = both_roots.plan(&[], Some(&PackId::new("base").unwrap()), &[]);
    assert_eq!(select_base.status, PlanStatus::Ready);
    assert_eq!(select_base.root, Some(PackId::new("base").unwrap()));
    let in_order = both_roots.plan_in_order(&[]);
    assert_eq!(in_order.status, PlanStatus::Blocked);
    assert_eq!(in_order.root, Some(PackId::new("sandbox").unwrap()));
}

#[test]
fn stale_ready_plan_rejects_changed_dependencies_ordering_and_conflicts() {
    let tmp = tempfile::tempdir().unwrap();
    let base = tmp.path().join("base");
    let mods = tmp.path().join("mods");
    let mod_a = mods.join("mod-a");
    let mod_b = mods.join("mod-b");
    fs::create_dir_all(&base).unwrap();
    fs::create_dir_all(&mod_a).unwrap();
    fs::create_dir_all(&mod_b).unwrap();
    fs::write(base.join("mod.json"), manifest("base", "base", "")).unwrap();
    fs::write(base.join("meta.json"), "{}").unwrap();
    fs::write(mod_a.join("mod.json"), manifest("mod-a", "overlay", "")).unwrap();
    fs::write(mod_b.join("mod.json"), manifest("mod-b", "overlay", "")).unwrap();

    let cat1 = PackCatalog::<TestExt>::scan_with_roots(
        &[ScanPath::Pack(base.clone())],
        &[ScanPath::Folder(mods.clone())],
        &[],
    );
    let ready_plan = cat1.plan(
        &[],
        None,
        &[
            ModEntry {
                id: PackId::new("mod-a").unwrap(),
                enabled: true,
            },
            ModEntry {
                id: PackId::new("mod-b").unwrap(),
                enabled: true,
            },
        ],
    );
    assert_eq!(ready_plan.status, PlanStatus::Ready);

    // 1. mod-b now requires an absent dependency -> stale plan rejected.
    fs::write(
        mod_b.join("mod.json"),
        manifest("mod-b", "overlay", r#","requires":{"missing":"^1.0"}"#),
    )
    .unwrap();
    let mut cat_missing = PackCatalog::<TestExt>::scan_with_roots(
        &[ScanPath::Pack(base.clone())],
        &[ScanPath::Folder(mods.clone())],
        &[],
    );
    assert!(cat_missing.packs_for_plan(&ready_plan).is_none());
    assert!(
        cat_missing
            .load_plan(&minimal_spec(), &ready_plan, &LoadOptions::default())
            .is_err()
    );

    // 2. mod-b now conflicts with mod-a -> stale plan rejected.
    fs::write(
        mod_b.join("mod.json"),
        manifest("mod-b", "overlay", r#","conflicts":{"mod-a":"*"}"#),
    )
    .unwrap();
    let cat_conflict = PackCatalog::<TestExt>::scan_with_roots(
        &[ScanPath::Pack(base.clone())],
        &[ScanPath::Folder(mods.clone())],
        &[],
    );
    assert!(cat_conflict.packs_for_plan(&ready_plan).is_none());

    // 3. mod-b now declares load_before mod-a (violating [base, mod-a, mod-b]) -> rejected.
    fs::write(
        mod_b.join("mod.json"),
        manifest("mod-b", "overlay", r#","load_before":["mod-a"]"#),
    )
    .unwrap();
    let cat_order = PackCatalog::<TestExt>::scan_with_roots(
        &[ScanPath::Pack(base)],
        &[ScanPath::Folder(mods)],
        &[],
    );
    assert!(cat_order.packs_for_plan(&ready_plan).is_none());
}

#[cfg(unix)]
#[test]
fn non_regular_files_in_packs_and_mods_never_block_discovery_or_fingerprinting() {
    use kit_pack::report::KitPackErrorKind;
    use kit_pack::source::{
        ContainerFormat, MemorySource, PackSource, SourceError, SourceErrorKind,
    };
    use std::io::Read;
    use std::path::Path;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::time::Duration;

    struct DummyZipContainer {
        open_file_calls: AtomicUsize,
    }
    impl ContainerFormat for DummyZipContainer {
        fn claims(&self, file_name: &str) -> bool {
            file_name.ends_with(".zip")
        }
        fn open_file(
            &self,
            path: &Path,
            mut file: fs::File,
        ) -> Result<Box<dyn PackSource>, SourceError> {
            self.open_file_calls.fetch_add(1, Ordering::SeqCst);
            let mut buf = Vec::new();
            file.read_to_end(&mut buf).map_err(|e| SourceError {
                source_label: path.display().to_string(),
                path: None,
                kind: SourceErrorKind::Io(e.kind()),
            })?;
            Ok(Box::new(
                MemorySource::new(path.display().to_string()).with("mod.json", buf),
            ))
        }
    }

    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        use std::os::unix::net::UnixListener;

        let tmp = tempfile::tempdir().unwrap();
        let base = tmp.path().join("base");
        let mods = tmp.path().join("mods");
        fs::create_dir_all(base.join("assets")).unwrap();
        fs::create_dir_all(&mods).unwrap();

        fs::write(base.join("mod.json"), manifest("base", "base", "")).unwrap();
        fs::write(base.join("meta.json"), "{}").unwrap();
        let asset = base.join("assets/sprite.bin");
        fs::write(&asset, b"real-bytes").unwrap();

        // 1. A FIFO and a Unix domain socket in `mods/` whose extensions ARE
        //    claimed by a ContainerFormat are rejected as Invalid(NotRegularFile)
        //    without calling `open_file` and without marking the scan incomplete.
        let mod_fifo = mods.join("rogue.zip");
        assert!(
            std::process::Command::new("mkfifo")
                .arg(&mod_fifo)
                .status()
                .unwrap()
                .success()
        );
        let mod_sock = mods.join("rogue_sock.zip");
        let _listener = UnixListener::bind(&mod_sock).unwrap();

        // Also place a valid `.zip` file to verify `open_file` runs on it.
        fs::write(mods.join("good.zip"), manifest("good-zip", "overlay", "")).unwrap();

        // 2. A folder `mods/fifo-mod/` whose `mod.json` is a FIFO must be routed
        //    through validation (`Invalid(NotRegularFile)`), never `Ignored(NoDescriptor)`.
        let fifo_mod = mods.join("fifo-mod");
        fs::create_dir_all(&fifo_mod).unwrap();
        assert!(
            std::process::Command::new("mkfifo")
                .arg(fifo_mod.join("mod.json"))
                .status()
                .unwrap()
                .success()
        );

        let zip = DummyZipContainer {
            open_file_calls: AtomicUsize::new(0),
        };
        let containers: [&dyn ContainerFormat; 1] = [&zip];
        let mut cat = PackCatalog::<TestExt>::scan_with_roots(
            &[ScanPath::Pack(base.clone())],
            &[ScanPath::Folder(mods.clone())],
            &containers,
        );
        assert_eq!(zip.open_file_calls.load(Ordering::SeqCst), 1);
        assert!(
            cat.ignored().is_empty(),
            "FIFO mod.json must not be ignored"
        );
        assert!(
            cat.incomplete().is_none(),
            "special files (FIFOs/sockets) are conclusive failures, not incomplete scans"
        );
        assert_eq!(cat.invalid().len(), 3);
        assert!(cat.invalid().iter().all(|inv| matches!(
            inv.error.kind.as_ref(),
            KitPackErrorKind::Source(src) if matches!(src.kind, SourceErrorKind::NotRegularFile)
        )));

        // 3. Direct safe-open helpers reject FIFOs, sockets, and unsafe segments immediately.
        assert!(matches!(
            kit_io::open_regular_nonblocking(&mod_fifo),
            Err(kit_io::RegularOpenError::NotRegularFile)
        ));
        assert!(matches!(
            kit_io::open_regular_nonblocking(&mod_sock),
            Err(kit_io::RegularOpenError::NotRegularFile)
        ));
        assert!(matches!(
            kit_io::open_regular_under_root(&fifo_mod, &["mod.json"]),
            Err(kit_io::RegularOpenError::NotRegularFile)
        ));
        assert!(matches!(
            kit_io::open_regular_under_root(&mods, &["rogue_sock.zip"]),
            Err(kit_io::RegularOpenError::NotRegularFile)
        ));
        assert!(matches!(
            zip.open(&mod_fifo),
            Err(SourceError {
                kind: SourceErrorKind::NotRegularFile,
                ..
            })
        ));
        assert!(matches!(
            zip.open(&mod_sock),
            Err(SourceError {
                kind: SourceErrorKind::NotRegularFile,
                ..
            })
        ));
        for bad in [&[".."][..], &["."], &["/etc/passwd"], &["a/b"], &[""], &[]] {
            assert!(
                matches!(
                    kit_io::open_regular_under_root(&base, bad),
                    Err(kit_io::RegularOpenError::Io(ref e))
                        if e.kind() == std::io::ErrorKind::InvalidInput
                ),
                "bad segment {bad:?} must be rejected"
            );
        }

        // 4. Mount the valid base pack, then swap the regular asset for a FIFO
        //    before fingerprinting: `stack_fingerprint` exercises `open_regular_under_root`
        //    and returns NotRegularFile instead of blocking indefinitely.
        let plan = cat.plan(&[], None, &[]);
        assert_eq!(plan.status, PlanStatus::Ready);
        let content = cat
            .load_plan(&minimal_spec(), &plan, &LoadOptions::default())
            .unwrap();
        fs::remove_file(&asset).unwrap();
        assert!(
            std::process::Command::new("mkfifo")
                .arg(&asset)
                .status()
                .unwrap()
                .success()
        );
        let fp_err = content
            .stack_fingerprint()
            .expect_err("FIFO asset must fail fingerprinting without blocking");
        assert!(matches!(fp_err.kind, SourceErrorKind::NotRegularFile));

        // 5. Re-scanning a pack containing that FIFO fails discovery cleanly with NotRegularFile.
        let (_, open_err) = PackCatalog::<TestExt>::open_dirs(&[base])
            .expect_err("open_dirs must reject a pack containing a FIFO");
        assert!(matches!(
            open_err.kind.as_ref(),
            KitPackErrorKind::Source(src) if matches!(src.kind, SourceErrorKind::NotRegularFile)
        ));

        let _ = tx.send(());
    });

    rx.recv_timeout(Duration::from_secs(5))
        .expect("FIFO regression test must complete promptly without blocking");
}
