//! Hot reload: one changed file is parsed again and only its document is
//! recomposed; a broken edit changes nothing.

mod support;

use kit_diag::SourceMap;
use kit_pack::compose::DocWire;
use kit_pack::discovery::open_pack;
use kit_pack::loader::{LoadOptions, Reloaded, load};
use kit_pack::report::KitPackErrorKind;
use kit_pack::source::{DirectorySource, PackSource, RelPath};
use serde_json::{Value, json};
use std::fs;
use std::path::Path;
use std::sync::Arc;
use support::*;

fn write_tree(dir: &Path, src: &dyn PackSource) {
    for path in src.list().expect("list") {
        let full = dir.join(path.as_str());
        fs::create_dir_all(full.parent().expect("parent")).expect("mkdir");
        fs::write(full, src.read(&path).expect("read")).expect("write");
    }
}

fn items(content: &kit_pack::loader::Content) -> Value {
    match content.value("items") {
        Some(DocWire::File(v)) => v,
        other => panic!("{other:?}"),
    }
}

#[test]
fn a_changed_patch_recomposes_only_its_document() {
    let root_dir = tempfile::tempdir().expect("tempdir");
    let mod_dir = tempfile::tempdir().expect("tempdir");
    write_tree(root_dir.path(), &root_source());
    let tweaks = overlay(
        "tweaks",
        json!({}),
        &[
            ("patches/data/items.json", r#"{"1": {"price": 11}}"#),
            (
                "patches/data/dialogue/town.json",
                r#"{"hello": {"say": "Hi"}}"#,
            ),
            ("patches/maps/cave.json", r#"{"palette": 9}"#),
        ],
    );
    write_tree(mod_dir.path(), &tweaks);
    let mut sources = SourceMap::new();
    let root = open_pack::<TestExt>(
        Arc::new(DirectorySource::new(root_dir.path())),
        &mut sources,
    )
    .expect("root");
    let tweaks = open_pack::<TestExt>(Arc::new(DirectorySource::new(mod_dir.path())), &mut sources)
        .expect("overlay");
    let root_label = root.source.label().to_owned();
    let mod_label = tweaks.source.label().to_owned();
    let mut content = load(
        &content_spec(),
        &[&root, &tweaks],
        &LoadOptions::default(),
        &mut sources,
    )
    .expect("loads");
    let before = sources.parse_counts().clone();
    let count = |s: &SourceMap, label: &str, path: &str| {
        s.parse_counts()
            .get(&(label.to_owned(), path.to_owned()))
            .copied()
            .unwrap_or(0)
    };

    fs::write(
        mod_dir.path().join("patches/data/items.json"),
        r#"{"1": {"price": 12}}"#,
    )
    .expect("edit");
    let path = RelPath::parse("patches/data/items.json").expect("path");
    let done = content
        .reload(&tweaks.manifest.id, &path, &mut sources)
        .expect("reloads");
    assert_eq!(done, Reloaded::Recomposed("items".into()));
    assert_eq!(items(&content)[0]["price"], json!(12));
    assert_eq!(count(&sources, &mod_label, "patches/data/items.json"), 2);
    for ((label, file), n) in &before {
        if file != "patches/data/items.json" {
            assert_eq!(count(&sources, label, file), *n, "{label}/{file} untouched");
        }
    }
    let Some(DocWire::Dir(dialogue)) = content.value("dialogue") else {
        panic!("dialogue")
    };
    assert_eq!(dialogue["town.json"]["hello"]["text"], json!(["Hi"]));

    // A broken edit reports and keeps the previous content.
    fs::write(mod_dir.path().join("patches/data/items.json"), "{\"1\": ").expect("edit");
    let report = content
        .reload(&tweaks.manifest.id, &path, &mut sources)
        .unwrap_err();
    assert!(matches!(
        &*report.errors[0].kind,
        KitPackErrorKind::Syntax(_)
    ));
    assert_eq!(items(&content)[0]["price"], json!(12));
    fs::write(
        mod_dir.path().join("patches/data/items.json"),
        r#"{"1": {"price": -1}}"#,
    )
    .expect("edit");
    let report = content
        .reload(&tweaks.manifest.id, &path, &mut sources)
        .unwrap_err();
    assert!(matches!(
        &*report.errors[0].kind,
        KitPackErrorKind::Patch(_)
    ));
    assert_eq!(items(&content)[0]["price"], json!(12));
    let ledger = content.ledger().expect("ledger");
    assert!(ledger.paths() > 0, "the ledger survived the failed reloads");

    // A lazy document not yet requested picks the change up on request.
    fs::write(
        mod_dir.path().join("patches/maps/cave.json"),
        r#"{"palette": 10}"#,
    )
    .expect("edit");
    let lazy = RelPath::parse("patches/maps/cave.json").expect("path");
    let done = content
        .reload(&tweaks.manifest.id, &lazy, &mut sources)
        .expect("reloads");
    assert_eq!(done, Reloaded::Pending("maps/cave.json".into()));
    assert_eq!(count(&sources, &root_label, "maps/cave.json"), 0);
    let cave = content
        .doc("maps/cave.json", &mut sources)
        .expect("composes");
    assert!(format!("{cave:?}").contains("10"));

    // A base file reload re-reads that file only.
    fs::write(
        root_dir.path().join("data/items.json"),
        r#"[{"id": 1, "name": "Tonic", "price": 1}]"#,
    )
    .expect("edit");
    let base = RelPath::parse("data/items.json").expect("path");
    content
        .reload(&root.manifest.id, &base, &mut sources)
        .expect("reloads");
    assert_eq!(
        items(&content),
        json!([{"id": 1, "name": "Tonic", "price": 12}])
    );
    assert_eq!(count(&sources, &root_label, "data/items.json"), 2);
    assert_eq!(count(&sources, &root_label, "data/dialogue/town.json"), 1);
}
