//! Assets: two overlays supplying one file are classified like two writes
//! of one field (an unordered pair with different bytes is refused under
//! the default options), and `Content::asset` resolves where a file comes
//! from, root or overlay.

mod support;

use kit_diag::SourceMap;
use kit_pack::compose::Provenance;
use kit_pack::loader::{AssetConflict, LoadOptions, load};
use kit_pack::manifest::PackId;
use kit_pack::provenance::ConflictKind;
use kit_pack::report::KitPackErrorKind;
use kit_pack::source::RelPath;
use serde_json::json;
use support::*;

fn id(raw: &str) -> PackId {
    PackId::new(raw).expect("id")
}

fn path(raw: &str) -> RelPath {
    RelPath::parse(raw).expect("path")
}

const HERO: &str = "assets/art/hero.png";

#[test]
fn unordered_overlays_replacing_one_asset_differently_are_refused() {
    let mut sources = SourceMap::new();
    let root = open(root_source(), &mut sources);
    let a = open(overlay("a", json!({}), &[(HERO, "red")]), &mut sources);
    let b = open(overlay("b", json!({}), &[(HERO, "blue")]), &mut sources);
    let report = load(
        &content_spec(),
        &[&root, &a, &b],
        &LoadOptions::default(),
        &mut sources,
    )
    .expect_err("refused");
    let [error] = report.errors.as_slice() else {
        panic!("{report:?}")
    };
    let KitPackErrorKind::AssetConflict(conflict) = &*error.kind else {
        panic!("{error:?}")
    };
    assert_eq!(
        *conflict,
        AssetConflict {
            path: path("art/hero.png"),
            kind: ConflictKind::UnorderedFieldConflict,
            earlier: id("a"),
            later: id("b"),
        }
    );
    assert_eq!(error.pack, Some(id("b")));
    assert!(error.to_string().contains("load_after"), "{error}");
}

#[test]
fn ordered_or_identical_replacements_load_and_are_recorded() {
    let mut sources = SourceMap::new();
    let root = open(root_source(), &mut sources);
    let a = open(overlay("a", json!({}), &[(HERO, "red")]), &mut sources);
    let same = open(overlay("same", json!({}), &[(HERO, "red")]), &mut sources);
    let after = open(
        overlay("after", json!({"load_after": ["same"]}), &[(HERO, "blue")]),
        &mut sources,
    );
    let content = load(
        &content_spec(),
        &[&root, &a, &same, &after],
        &LoadOptions::default(),
        &mut sources,
    )
    .expect("loads");
    let conflict = |kind, earlier: &str, later: &str| AssetConflict {
        path: path("art/hero.png"),
        kind,
        earlier: id(earlier),
        later: id(later),
    };
    assert_eq!(
        content.asset_conflicts(),
        [
            conflict(ConflictKind::IntentionalOverride, "same", "after"),
            conflict(ConflictKind::RedundantIdenticalWrite, "a", "same"),
        ]
    );
    let hero = content.asset(&path("art/hero.png")).expect("supplied");
    assert_eq!((hero.layer, hero.pack), (3, &id("after")));
    assert_eq!(hero.file, path(HERO));
    assert_eq!(hero.read().expect("reads"), b"blue");
}

#[test]
fn a_root_asset_resolves_at_its_own_path_and_replacing_it_is_no_conflict() {
    let mut sources = SourceMap::new();
    let root = open(root_source(), &mut sources);
    let content = load(
        &content_spec(),
        &[&root],
        &LoadOptions::default(),
        &mut sources,
    )
    .expect("loads");
    let hero = content.asset(&path("art/hero.png")).expect("supplied");
    assert_eq!((hero.layer, hero.pack), (0, &id("base")));
    assert_eq!(hero.file, path("art/hero.png"));
    assert_eq!(hero.read().expect("reads"), b"not really a png");
    assert!(content.asset(&path("art/villain.png")).is_none());

    let skin = open(overlay("skin", json!({}), &[(HERO, "x")]), &mut sources);
    let content = load(
        &content_spec(),
        &[&root, &skin],
        &LoadOptions::default(),
        &mut sources,
    )
    .expect("loads");
    assert!(content.asset_conflicts().is_empty());
    assert_eq!(
        content.asset(&path("art/hero.png")).expect("supplied").file,
        path(HERO)
    );
}

#[test]
fn without_provenance_assets_are_not_classified_like_documents() {
    let mut sources = SourceMap::new();
    let root = open(root_source(), &mut sources);
    let a = open(overlay("a", json!({}), &[(HERO, "red")]), &mut sources);
    let b = open(overlay("b", json!({}), &[(HERO, "blue")]), &mut sources);
    let options = LoadOptions {
        provenance: Provenance::Off,
        ..LoadOptions::default()
    };
    let content = load(&content_spec(), &[&root, &a, &b], &options, &mut sources).expect("loads");
    assert!(content.asset_conflicts().is_empty());
    let hero = content.asset(&path("art/hero.png")).expect("supplied");
    assert_eq!(hero.read().expect("reads"), b"blue");
}
