//! References out of lazy documents and family members: eager tables are
//! final after mount, so a lazy map's references into them are checked
//! exactly when the map composes (`doc`, `check`), and a family loaded
//! eagerly is checked at `load` once every eager table composed.

mod support;

use kit_diag::SourceMap;
use kit_pack::constraints::Violation;
use kit_pack::content::{ContentSpec, Site};
use kit_pack::loader::{Content, LoadOptions, check, load};
use kit_pack::report::{KitPackErrorKind, Report};
use kit_pack::source::MemorySource;
use serde_json::json;
use support::*;

const CAVE_WITH_CHEST: &str = r#"{"name": "cave", "palette": 7, "chest": 2, "tiles": [[3]]}"#;

fn root_with_chest() -> MemorySource {
    root_source().with("maps/cave.json", CAVE_WITH_CHEST)
}

fn mount(
    spec: &ContentSpec,
    root: MemorySource,
    overlays: Vec<MemorySource>,
) -> (Result<Content, Report>, Report, SourceMap) {
    let mut sources = SourceMap::new();
    let mut packs = vec![open(root, &mut sources)];
    for o in overlays {
        packs.push(open(o, &mut sources));
    }
    let refs: Vec<_> = packs.iter().collect();
    let checked = check(spec, &refs, &LoadOptions::default(), &mut sources);
    let loaded = load(spec, &refs, &LoadOptions::default(), &mut sources);
    (loaded, checked, sources)
}

/// The dangling references in `report`, as `(pointer, key, blamed pack)`.
fn dangling(report: &Report) -> Vec<(String, String, Option<String>)> {
    report
        .errors
        .iter()
        .filter_map(|e| match &*e.kind {
            KitPackErrorKind::Constraint(Violation::DanglingRef { key, .. }) => Some((
                e.pointer(),
                key.name(),
                e.pack.as_ref().map(|p| p.as_str().to_owned()),
            )),
            _ => None,
        })
        .collect()
}

fn purge(key: i64) -> MemorySource {
    overlay(
        "purge",
        json!({}),
        &[(
            "patches/data/items.json",
            &format!(r#"{{"$delete": [{key}]}}"#),
        )],
    )
}

#[test]
fn deleting_a_row_only_a_lazy_map_references_fails_doc_and_check() {
    let (loaded, checked, mut sources) = mount(&content_spec(), root_with_chest(), vec![purge(2)]);
    let mut content = loaded.expect("load leaves lazy maps unread");
    let parses = sources
        .parse_counts()
        .get(&("root".to_owned(), "maps/cave.json".to_owned()))
        .copied();
    assert_eq!(parses, Some(1), "only `check` read the map");
    let expected = vec![(
        "/chest".to_owned(),
        "2".to_owned(),
        Some("purge".to_owned()),
    )];
    assert_eq!(dangling(&checked), expected, "{checked:?}");
    for attempt in 0..2 {
        let report = content
            .doc("maps/cave.json", &mut sources)
            .expect_err("dangling chest");
        assert_eq!(dangling(&report), expected, "attempt {attempt}");
        assert!(content.get("maps/cave.json").is_none(), "nothing kept");
    }
    let rendered = checked.render(&sources);
    assert!(rendered.contains("root/maps/cave.json:1:"), "{rendered}");
    assert!(
        content.doc("maps/field.json", &mut sources).is_ok(),
        "an unaffected map still composes"
    );
}

#[test]
fn patching_a_lazy_map_to_a_missing_row_fails_doc_and_check() {
    let chest = overlay(
        "chest",
        json!({}),
        &[("patches/maps/field.json", "{\n  \"chest\": 42\n}")],
    );
    let (loaded, checked, mut sources) = mount(&content_spec(), root_source(), vec![chest]);
    let mut content = loaded.expect("load leaves lazy maps unread");
    let expected = vec![(
        "/chest".to_owned(),
        "42".to_owned(),
        Some("chest".to_owned()),
    )];
    assert_eq!(dangling(&checked), expected, "{checked:?}");
    for _ in 0..2 {
        let report = content
            .doc("maps/field.json", &mut sources)
            .expect_err("dangling chest");
        assert_eq!(dangling(&report), expected);
        let rendered = report.render(&sources);
        assert!(
            rendered.contains("chest/patches/maps/field.json:2:12"),
            "{rendered}"
        );
    }
}

#[test]
fn a_reference_to_a_kept_or_added_row_composes() {
    let add = overlay(
        "add",
        json!({}),
        &[
            (
                "patches/data/items.json",
                r#"{"$add": {"9": {"name": "Lamp", "price": 5}}}"#,
            ),
            ("patches/maps/field.json", r#"{"chest": 9}"#),
        ],
    );
    let (loaded, checked, mut sources) = mount(&content_spec(), root_with_chest(), vec![add]);
    assert!(checked.errors.is_empty(), "{checked:?}");
    let mut content = loaded.expect("loads");
    assert!(content.doc("maps/field.json", &mut sources).is_ok());
    assert!(content.doc("maps/cave.json", &mut sources).is_ok());
}

#[test]
fn an_eagerly_loaded_family_is_checked_at_load_after_every_eager_table() {
    let spec = ContentSpec::builder(pack_spec())
        .file("items", "data/items.json")
        .merged_dir("dialogue", "data/dialogue", "json")
        .each_file("maps", "maps", "json")
        .codec(Site::Rows("dialogue".into()), Lines)
        .codec(Site::Root("maps".into()), Shift)
        .extra_dir("scripts")
        .build()
        .expect("valid spec");
    let (loaded, checked, _) = mount(&spec, root_with_chest(), vec![purge(2)]);
    let report = loaded.expect_err("the eager map dangles");
    let expected = vec![(
        "/chest".to_owned(),
        "2".to_owned(),
        Some("purge".to_owned()),
    )];
    assert_eq!(dangling(&report), expected, "{report:?}");
    assert_eq!(dangling(&checked), expected, "reported once by check");
    let (loaded, _, _) = mount(&spec, root_with_chest(), vec![]);
    assert!(loaded.is_ok(), "the reference holds without the purge");
}

#[test]
fn a_failed_eager_document_does_not_cascade_into_lazy_references() {
    let typo = overlay(
        "typo",
        json!({}),
        &[("patches/data/items.json", r#"{"2": {"price": "x"}}"#)],
    );
    let (_, checked, _) = mount(&content_spec(), root_with_chest(), vec![typo]);
    assert_eq!(checked.errors.len(), 1, "{checked:?}");
    assert!(dangling(&checked).is_empty());
}
