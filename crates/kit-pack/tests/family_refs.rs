//! References to family members: `Ty::Ref` naming an `each_file` family
//! takes the member's file stem as its key, and a member exists when a root
//! or overlay file supplies it. Checked at `load` from eager documents, when
//! a lazy member composes, by `check`, and on reload.

mod support;

use kit_diag::SourceMap;
use kit_pack::constraints::Violation;
use kit_pack::content::{ContentSpec, ContentSpecError};
use kit_pack::discovery::open_pack;
use kit_pack::key::{Atom, KeyTy};
use kit_pack::loader::{LoadOptions, Reloaded, check, load};
use kit_pack::report::{KitPackError, KitPackErrorKind, Report};
use kit_pack::source::{DirectorySource, PackSource, RelPath};
use kit_pack::ty::{FieldDef, PackSpec, Rows, SpecProblem, Ty, validate_spec};
use serde_json::json;
use std::collections::BTreeMap;
use std::fs;
use std::path::Path;
use std::sync::Arc;
use support::*;

fn map_ref() -> Ty {
    Ty::Ref {
        table: "maps".into(),
        key: KeyTy::str(16),
    }
}

fn fields<'p>(pack: &'p mut PackSpec, doc: &str) -> &'p mut BTreeMap<String, FieldDef> {
    match &mut pack.docs.get_mut(doc).expect("doc").root {
        Ty::Struct(st) => &mut st.fields,
        Ty::Table(t) => match &mut t.rows {
            Rows::Uniform(Ty::Struct(st)) => &mut st.fields,
            other => panic!("{other:?}"),
        },
        other => panic!("{other:?}"),
    }
}

/// The test game with items found in a map and maps exiting to maps.
fn pack_with_map_refs(target: Ty) -> PackSpec {
    let mut pack = pack_spec();
    fields(&mut pack, "items").insert("found_in".into(), FieldDef::opt(target.clone()));
    fields(&mut pack, "maps").insert("exit".into(), FieldDef::opt(target));
    pack
}

fn builder(pack: PackSpec) -> kit_pack::content::ContentSpecBuilder {
    ContentSpec::builder(pack)
        .file("items", "data/items.json")
        .merged_dir("dialogue", "data/dialogue", "json")
        .each_file("maps", "maps", "json")
        .lazy("maps")
        .open_family("maps")
}

fn spec() -> ContentSpec {
    builder(pack_with_map_refs(map_ref()))
        .build()
        .expect("valid spec")
}

fn missing_map(report: &Report) -> Vec<(String, Option<&str>, String)> {
    report
        .errors
        .iter()
        .map(|e: &KitPackError| match &*e.kind {
            KitPackErrorKind::Constraint(Violation::DanglingRef { table, key, .. }) => {
                let [Atom::Str(stem)] = key.0.as_slice() else {
                    panic!("{key:?}")
                };
                assert_eq!(table, "maps");
                (
                    stem.clone(),
                    e.pack.as_ref().map(|p| p.as_str()),
                    e.pointer(),
                )
            }
            other => panic!("{other:?}"),
        })
        .collect()
}

#[test]
fn an_eager_reference_to_a_missing_member_is_refused_at_load() {
    let mut sources = SourceMap::new();
    let root = open(root_source(), &mut sources);
    let lost = open(
        overlay(
            "lost",
            json!({}),
            &[("patches/data/items.json", r#"{"1": {"found_in": "attic"}}"#)],
        ),
        &mut sources,
    );
    let report = load(
        &spec(),
        &[&root, &lost],
        &LoadOptions::default(),
        &mut sources,
    )
    .expect_err("dangles");
    assert_eq!(
        missing_map(&report),
        [("attic".to_owned(), Some("lost"), "/1/found_in".to_owned())]
    );
    let found = open(
        overlay(
            "found",
            json!({}),
            &[("patches/data/items.json", r#"{"1": {"found_in": "cave"}}"#)],
        ),
        &mut sources,
    );
    load(
        &spec(),
        &[&root, &found],
        &LoadOptions::default(),
        &mut sources,
    )
    .expect("cave exists");
}

#[test]
fn a_member_an_overlay_adds_is_a_valid_target() {
    let mut sources = SourceMap::new();
    let root = open(root_source(), &mut sources);
    let attic = open(
        overlay(
            "attic",
            json!({}),
            &[
                (
                    "patches/maps/attic.json",
                    r#"{"name": "attic", "palette": 2, "tiles": [[1]], "exit": "cave"}"#,
                ),
                ("patches/data/items.json", r#"{"1": {"found_in": "attic"}}"#),
            ],
        ),
        &mut sources,
    );
    let mut content = load(
        &spec(),
        &[&root, &attic],
        &LoadOptions::default(),
        &mut sources,
    )
    .expect("the added member exists");
    content
        .doc("maps/attic.json", &mut sources)
        .expect("its exit exists");
}

#[test]
fn a_lazy_member_referencing_a_missing_member_fails_when_it_composes() {
    let mut sources = SourceMap::new();
    let root = open(root_source(), &mut sources);
    let tunnel = open(
        overlay(
            "tunnel",
            json!({}),
            &[("patches/maps/cave.json", r#"{"exit": "nowhere"}"#)],
        ),
        &mut sources,
    );
    let mut content = load(
        &spec(),
        &[&root, &tunnel],
        &LoadOptions::default(),
        &mut sources,
    )
    .expect("lazy members wait");
    let report = content
        .doc("maps/cave.json", &mut sources)
        .expect_err("dangles");
    assert_eq!(
        missing_map(&report),
        [("nowhere".to_owned(), Some("tunnel"), "/exit".to_owned())]
    );
    let report = check(
        &spec(),
        &[&root, &tunnel],
        &LoadOptions::default(),
        &mut sources,
    );
    assert_eq!(missing_map(&report).len(), 1, "{report:?}");
}

fn write_tree(dir: &Path, src: &dyn PackSource) {
    for path in src.list().expect("list") {
        let full = dir.join(path.as_str());
        fs::create_dir_all(full.parent().expect("parent")).expect("mkdir");
        fs::write(full, src.read(&path).expect("read")).expect("write");
    }
}

#[test]
fn reloading_a_patch_checks_its_family_references_again() {
    let root_dir = tempfile::tempdir().expect("tempdir");
    let mod_dir = tempfile::tempdir().expect("tempdir");
    write_tree(root_dir.path(), &root_source());
    write_tree(
        mod_dir.path(),
        &overlay(
            "moves",
            json!({}),
            &[("patches/data/items.json", r#"{"1": {"found_in": "cave"}}"#)],
        ),
    );
    let mut sources = SourceMap::new();
    let root = open_pack::<TestExt>(
        Arc::new(DirectorySource::new(root_dir.path())),
        &mut sources,
    )
    .expect("root");
    let moves = open_pack::<TestExt>(Arc::new(DirectorySource::new(mod_dir.path())), &mut sources)
        .expect("overlay");
    let id = moves.manifest.id.clone();
    let mut content = load(
        &spec(),
        &[&root, &moves],
        &LoadOptions::default(),
        &mut sources,
    )
    .expect("loads");
    let patch = RelPath::parse("patches/data/items.json").expect("path");
    fs::write(
        mod_dir.path().join(patch.as_str()),
        r#"{"1": {"found_in": "vault"}}"#,
    )
    .expect("write");
    let report = content
        .reload(&id, &patch, &mut sources)
        .expect_err("dangles");
    assert_eq!(
        missing_map(&report),
        [("vault".to_owned(), Some("moves"), "/1/found_in".to_owned())]
    );
    fs::write(
        mod_dir.path().join(patch.as_str()),
        r#"{"1": {"found_in": "field"}}"#,
    )
    .expect("write");
    assert_eq!(
        content.reload(&id, &patch, &mut sources).expect("exists"),
        Reloaded::Recomposed("items".into())
    );
}

#[test]
fn only_a_content_spec_family_with_a_string_key_is_a_reference_target() {
    // The engine alone knows no placements, so no families.
    assert!(validate_spec(&pack_with_map_refs(map_ref())).is_err());
    let err = builder(pack_with_map_refs(Ty::Ref {
        table: "maps".into(),
        key: KeyTy::int(3),
    }))
    .build()
    .unwrap_err();
    assert!(
        matches!(&err, ContentSpecError::Spec(e) if e.problem == SpecProblem::BadTableName),
        "{err:?}"
    );
    let err = builder(pack_with_map_refs(Ty::Ref {
        table: "rooms".into(),
        key: KeyTy::str(16),
    }))
    .build()
    .unwrap_err();
    assert!(matches!(err, ContentSpecError::Spec(_)), "{err:?}");
    // A family named like a table would make the reference ambiguous.
    let mut pack = pack_with_map_refs(map_ref());
    if let Ty::Table(t) = &mut pack.docs.get_mut("dialogue").expect("doc").root {
        t.name = Some("maps".into());
    }
    let err = builder(pack).build().unwrap_err();
    assert_eq!(err, ContentSpecError::AmbiguousRefTarget("maps".into()));
}
