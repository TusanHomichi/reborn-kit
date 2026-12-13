//! The one loader: each file parsed once, lazy documents untouched until
//! asked for, shorthands expanded into ordinary writes, located errors,
//! conflict policy, and `check` as `load` plus every lazy document.

mod support;

use kit_diag::SourceMap;
use kit_pack::compose::DocWire;
use kit_pack::error::{PatchErrorKind, Seg};
use kit_pack::loader::{FileRole, LoadOptions, check, load};
use kit_pack::provenance::ConflictKind;
use kit_pack::report::KitPackErrorKind;
use kit_pack::source::RelPath;
use serde_json::{Value, json};
use support::*;

fn file_value(w: Option<DocWire>) -> Value {
    match w {
        Some(DocWire::File(v)) => v,
        other => panic!("one-file document expected, got {other:?}"),
    }
}

fn parses(sources: &SourceMap, label: &str, path: &str) -> usize {
    sources
        .parse_counts()
        .get(&(label.to_owned(), path.to_owned()))
        .copied()
        .unwrap_or(0)
}

#[test]
fn mount_parses_each_file_once_and_leaves_lazy_documents_unread() {
    let mut sources = SourceMap::new();
    let root = open(root_source(), &mut sources);
    let mods = open(
        overlay(
            "tweaks",
            json!({}),
            &[
                ("patches/data/items.json", r#"{"2": {"price": 6}}"#),
                ("patches/maps/cave.json", r#"{"palette": 8}"#),
                ("assets/art/hero.png", "new art"),
                ("scripts/intro.txt", "opaque to the kit"),
            ],
        ),
        &mut sources,
    );
    let spec = content_spec();
    let mut content = load(
        &spec,
        &[&root, &mods],
        &LoadOptions::default(),
        &mut sources,
    )
    .expect("loads");
    for (label, path) in [
        ("root", "mod.json"),
        ("root", "data/items.json"),
        ("root", "data/dialogue/town.json"),
        ("root", "data/dialogue/inn.json"),
        ("tweaks", "mod.json"),
        ("tweaks", "patches/data/items.json"),
        ("tweaks", "patches/maps/cave.json"),
    ] {
        assert_eq!(parses(&sources, label, path), 1, "{label}/{path}");
    }
    assert_eq!(parses(&sources, "root", "maps/cave.json"), 0, "lazy");
    assert_eq!(parses(&sources, "root", "maps/field.json"), 0, "lazy");
    assert_eq!(parses(&sources, "tweaks", "assets/art/hero.png"), 0);
    assert!(content.get("maps/cave.json").is_none());
    assert_eq!(
        file_value(content.value("items"))[1],
        json!({"id": 2, "name": "Rope", "price": 6, "bundle": [3]})
    );
    content
        .doc("maps/cave.json", &mut sources)
        .expect("composes");
    assert_eq!(parses(&sources, "root", "maps/cave.json"), 1);
    assert_eq!(parses(&sources, "root", "maps/field.json"), 0);
    assert_eq!(
        file_value(content.value("maps/cave.json"))["palette"],
        json!(8)
    );
    assert_eq!(
        content.assets[&RelPath::parse("art/hero.png").unwrap()].layer,
        1
    );
    let roles: Vec<FileRole> = content.packs[1].files.iter().map(|f| f.role).collect();
    assert_eq!(
        roles,
        [
            FileRole::Asset,
            FileRole::Patch,
            FileRole::Patch,
            FileRole::Extra
        ]
    );
}

#[test]
fn shorthand_expands_into_ordinary_writes_with_provenance() {
    let mut sources = SourceMap::new();
    let root = open(root_source(), &mut sources);
    let mods = open(
        overlay(
            "voices",
            json!({}),
            &[
                (
                    "patches/data/dialogue/town.json",
                    r#"{"hello": {"say": "Who|goes|there?"}}"#,
                ),
                ("patches/maps/field.json", r#"{"shift": 3}"#),
            ],
        ),
        &mut sources,
    );
    let mut content = load(
        &content_spec(),
        &[&root, &mods],
        &LoadOptions::default(),
        &mut sources,
    )
    .expect("loads");
    let Some(DocWire::Dir(files)) = content.value("dialogue") else {
        panic!("merged directory")
    };
    assert_eq!(
        files["town.json"]["hello"],
        json!({"speaker": "guard", "text": ["Who", "goes", "there?"]})
    );
    let path = [
        Seg::Doc("dialogue".into()),
        Seg::Key(kit_pack::key::Key::str("hello")),
        Seg::Field("text".into()),
    ];
    let ledger = content.ledger().expect("provenance on");
    let writer = ledger.last_writer(&path).and_then(|w| content.writer(w));
    assert_eq!(writer.map(|p| p.as_str()), Some("voices"));
    content
        .doc("maps/field.json", &mut sources)
        .expect("composes");
    assert_eq!(
        file_value(content.value("maps/field.json"))["palette"],
        json!(5)
    );
}

#[test]
fn shorthand_and_plain_edits_of_one_field_conflict_at_the_field() {
    let mut sources = SourceMap::new();
    let root = open(root_source(), &mut sources);
    let mods = open(
        overlay(
            "both",
            json!({}),
            &[(
                "patches/data/dialogue/town.json",
                "{\n  \"hello\": {\n    \"say\": \"a\",\n    \"text\": [\"b\"]\n  }\n}",
            )],
        ),
        &mut sources,
    );
    let report = load(
        &content_spec(),
        &[&root, &mods],
        &LoadOptions::default(),
        &mut sources,
    )
    .unwrap_err();
    let [error] = report.errors.as_slice() else {
        panic!("one error: {report}")
    };
    assert!(matches!(
        &*error.kind,
        KitPackErrorKind::ShorthandConflict { codec: "lines", field } if field == "text"
    ));
    assert_eq!(error.pointer(), "/hello/text");
    assert_eq!(error.pack.as_ref().map(|p| p.as_str()), Some("both"));
    let rendered = report.render(&sources);
    assert!(
        rendered.contains("both/patches/data/dialogue/town.json:4:13"),
        "{rendered}"
    );
}

#[test]
fn an_expansion_outside_its_declared_fields_is_refused() {
    let mut sources = SourceMap::new();
    let root = open(root_source(), &mut sources);
    let mods = open(
        overlay(
            "sly",
            json!({}),
            &[("patches/maps/cave.json", r#"{"shift": 13}"#)],
        ),
        &mut sources,
    );
    let spec = content_spec();
    let options = LoadOptions::default();
    let mut content = load(&spec, &[&root, &mods], &options, &mut sources).expect("lazy");
    let report = content.doc("maps/cave.json", &mut sources).unwrap_err();
    assert!(matches!(
        &*report.errors[0].kind,
        KitPackErrorKind::ShorthandOutsideWrites { codec: "shift", field } if field == "name"
    ));
    let report = check(&spec, &[&root, &mods], &options, &mut sources);
    assert_eq!(
        report.errors.len(),
        1,
        "check composes lazy documents: {report}"
    );
}

#[test]
fn engine_errors_are_located_in_the_file_that_caused_them() {
    let mut sources = SourceMap::new();
    let root = open(root_source(), &mut sources);
    let mods = open(
        overlay(
            "typo",
            json!({}),
            &[(
                "patches/data/items.json",
                "{\n  \"1\": {\"price\": 5},\n  \"2\": {\"price\": \"cheap\"}\n}",
            )],
        ),
        &mut sources,
    );
    let report = load(
        &content_spec(),
        &[&root, &mods],
        &LoadOptions::default(),
        &mut sources,
    )
    .unwrap_err();
    let [error] = report.errors.as_slice() else {
        panic!("one error: {report}")
    };
    assert!(matches!(
        &*error.kind,
        KitPackErrorKind::Patch(PatchErrorKind::WrongType(_))
    ));
    assert_eq!(error.pointer(), "/2/price");
    assert!(
        report
            .render(&sources)
            .contains("typo/patches/data/items.json:3:18"),
        "{}",
        report.render(&sources)
    );
}

#[test]
fn deleting_an_unknown_key_is_located_at_its_delete_element() {
    let mut sources = SourceMap::new();
    let root = open(root_source(), &mut sources);
    let mods = open(
        overlay(
            "prune",
            json!({}),
            &[
                ("patches/data/items.json", "{\n  \"$delete\": [3, 77]\n}"),
                (
                    "patches/data/dialogue/inn.json",
                    "{\"$delete\": [\n  \"rest\",\n  \"bye\"]}",
                ),
            ],
        ),
        &mut sources,
    );
    let report = check(
        &content_spec(),
        &[&root, &mods],
        &LoadOptions::default(),
        &mut sources,
    );
    let unknown: Vec<String> = report
        .errors
        .iter()
        .filter(|e| {
            matches!(
                &*e.kind,
                KitPackErrorKind::Patch(PatchErrorKind::UnknownDeleteKey)
            )
        })
        .map(|e| e.pointer())
        .collect();
    assert_eq!(unknown, ["/$delete/1", "/$delete/1"], "{report:?}");
    let rendered = report.render(&sources);
    for at in [
        "prune/patches/data/items.json:2:18",
        "prune/patches/data/dialogue/inn.json:3:3",
    ] {
        assert!(rendered.contains(at), "{at} in {rendered}");
    }
}

#[test]
fn every_layout_mistake_is_collected_not_just_the_first() {
    let mut sources = SourceMap::new();
    let root = open(root_source(), &mut sources);
    let mods = open(
        overlay(
            "messy",
            json!({"capabilities": ["engine-patch"]}),
            &[
                ("patches/data/nothing.json", "{}"),
                ("assets/data/items.json", "[]"),
                ("readme.txt", "hi"),
            ],
        ),
        &mut sources,
    );
    let report = load(
        &content_spec(),
        &[&root, &mods],
        &LoadOptions::default(),
        &mut sources,
    )
    .unwrap_err();
    let kinds: Vec<_> = report.errors.iter().map(|e| e.kind.as_ref()).collect();
    use KitPackErrorKind as Kind;
    assert!(
        matches!(
            kinds.as_slice(),
            [
                Kind::MissingHostCapability { .. },
                Kind::DocumentAsAsset { .. },
                Kind::UnknownPatchTarget { .. },
                Kind::UnexpectedFile { .. }
            ]
        ),
        "{kinds:?}"
    );
    let rendered = report.render(&sources);
    for (error, path) in report.errors[1..].iter().zip([
        "assets/data/items.json",
        "patches/data/nothing.json",
        "readme.txt",
    ]) {
        let at = error
            .at
            .as_ref()
            .unwrap_or_else(|| panic!("no location for {path}"));
        let file = sources.file(at.file).unwrap();
        assert_eq!(file.source_label, "messy");
        assert_eq!(file.path, path);
        assert!(file.text.is_empty());
        assert_eq!(at.span, kit_diag::Span::default());
        assert_eq!(at.pointer, kit_diag::JsonPointer::root());
        assert!(
            rendered.contains(&format!("messy/{path}:1:1")),
            "{rendered}"
        );
        assert!(
            !sources
                .parse_counts()
                .contains_key(&("messy".into(), path.into()))
        );
    }
    assert!(
        report
            .errors
            .iter()
            .all(|e| e.pack.as_ref().unwrap().as_str() == "messy")
    );
    let report = load(
        &content_spec(),
        &[&mods],
        &LoadOptions::default(),
        &mut sources,
    )
    .unwrap_err();
    assert!(matches!(
        &*report.errors[0].kind,
        KitPackErrorKind::BadLoadOrder { index: 0, .. }
    ));
}

#[test]
fn unordered_conflicts_are_refused_and_declared_order_is_intentional() {
    let mut sources = SourceMap::new();
    let root = open(root_source(), &mut sources);
    let first = open(
        overlay(
            "first",
            json!({}),
            &[("patches/data/items.json", r#"{"1": {"price": 1}}"#)],
        ),
        &mut sources,
    );
    let second = open(
        overlay(
            "second",
            json!({}),
            &[("patches/data/items.json", r#"{"1": {"price": 2}}"#)],
        ),
        &mut sources,
    );
    let spec = content_spec();
    let report = load(
        &spec,
        &[&root, &first, &second],
        &LoadOptions::default(),
        &mut sources,
    )
    .unwrap_err();
    assert!(matches!(
        &*report.errors[0].kind,
        KitPackErrorKind::Conflict {
            kind: ConflictKind::UnorderedFieldConflict,
            earlier: Some(e),
            later,
        } if e.as_str() == "first" && later.as_str() == "second"
    ));
    assert_eq!(report.errors[0].pointer(), "/1/price");
    let ordered = open(
        overlay(
            "second",
            json!({"load_after": ["first"]}),
            &[("patches/data/items.json", r#"{"1": {"price": 2}}"#)],
        ),
        &mut sources,
    );
    let content = load(
        &spec,
        &[&root, &first, &ordered],
        &LoadOptions::default(),
        &mut sources,
    )
    .expect("intentional override");
    assert_eq!(
        content.conflicts()[0].kind,
        ConflictKind::IntentionalOverride
    );
    assert_eq!(file_value(content.value("items"))[0]["price"], json!(2));
}

#[test]
fn a_root_without_a_required_document_fails() {
    let mut sources = SourceMap::new();
    let bare = open(
        kit_pack::source::MemorySource::new("bare")
            .with("mod.json", manifest("bare", "sandbox", json!({}))),
        &mut sources,
    );
    let report = load(
        &content_spec(),
        &[&bare],
        &LoadOptions::default(),
        &mut sources,
    )
    .unwrap_err();
    let missing: Vec<&str> = report
        .errors
        .iter()
        .filter_map(|e| match &*e.kind {
            KitPackErrorKind::MissingRequiredDoc { doc } => Some(doc.as_str()),
            _ => None,
        })
        .collect();
    assert_eq!(missing, ["dialogue", "items"]);
}
