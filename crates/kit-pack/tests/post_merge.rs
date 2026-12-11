//! Post-merge findings: references are checked only over a whole merged
//! state, each is located where the file an author fixes spells it, and
//! `check` reports every document's errors exactly once.

mod support;

use kit_diag::SourceMap;
use kit_pack::constraints::Violation;
use kit_pack::error::PatchErrorKind;
use kit_pack::loader::{LoadOptions, check, load};
use kit_pack::report::{KitPackErrorKind, Report};
use kit_pack::source::MemorySource;
use serde_json::json;
use support::*;

fn load_with(overlays: Vec<MemorySource>) -> (Result<kit_pack::Content, Report>, SourceMap) {
    let mut sources = SourceMap::new();
    let mut packs = vec![open(root_source(), &mut sources)];
    for o in overlays {
        packs.push(open(o, &mut sources));
    }
    let refs: Vec<_> = packs.iter().collect();
    let result = load(
        &content_spec(),
        &refs,
        &LoadOptions::default(),
        &mut sources,
    );
    (result, sources)
}

fn dangling(report: &Report) -> usize {
    report
        .errors
        .iter()
        .filter(|e| {
            matches!(
                *e.kind,
                KitPackErrorKind::Constraint(Violation::DanglingRef { .. })
            )
        })
        .count()
}

#[test]
fn a_failed_document_does_not_cascade_into_false_references() {
    let typo = overlay(
        "typo",
        json!({}),
        &[("patches/data/items.json", r#"{"2": {"price": "x"}}"#)],
    );
    let (result, _) = load_with(vec![typo]);
    let report = result.expect_err("refused");
    assert_eq!(report.errors.len(), 1, "{report:?}");
    assert!(matches!(
        *report.errors[0].kind,
        KitPackErrorKind::Patch(PatchErrorKind::WrongType(_))
    ));
}

#[test]
fn an_unrelated_layout_error_does_not_hide_real_dangling_references() {
    let purge = overlay(
        "purge",
        json!({}),
        &[
            ("patches/data/items.json", r#"{"$delete": [1]}"#),
            ("stray.txt", "x"),
        ],
    );
    let (result, _) = load_with(vec![purge]);
    let report = result.expect_err("refused");
    assert!(
        report
            .errors
            .iter()
            .any(|e| matches!(*e.kind, KitPackErrorKind::UnexpectedFile { .. }))
    );
    assert_eq!(
        dangling(&report),
        2,
        "the item upgrade and the dialogue gift"
    );
}

#[test]
fn dangling_references_are_located_where_each_file_spells_them() {
    let adds = overlay(
        "adds",
        json!({}),
        &[(
            "patches/data/items.json",
            "{\n  \"$add\": {\n    \"5\": {\"name\": \"Net\", \"price\": 3, \"upgrade\": 1}\n  }\n}",
        )],
    );
    let purge = overlay(
        "purge",
        json!({"load_after": ["adds"]}),
        &[("patches/data/items.json", r#"{"$delete": [1]}"#)],
    );
    let (result, sources) = load_with(vec![adds, purge]);
    let report = result.expect_err("refused");
    assert_eq!(dangling(&report), 3, "{report:?}");
    let mut pointers: Vec<String> = report.errors.iter().map(|e| e.pointer()).collect();
    pointers.sort();
    assert_eq!(pointers, ["/$add/5/upgrade", "/2/upgrade", "/rest/gift"]);
    let rendered = report.render(&sources);
    for at in [
        "root/data/items.json:4:52",
        "adds/patches/data/items.json:3:49",
        "root/data/dialogue/inn.json:2:61",
    ] {
        assert!(rendered.contains(at), "{at} in\n{rendered}");
    }
    assert!(
        report
            .errors
            .iter()
            .all(|e| e.pack.as_ref().is_some_and(|p| p.as_str() == "purge")),
        "blamed on the pack that deleted the target"
    );
}

#[test]
fn a_dangling_reference_added_to_a_set_is_blamed_on_the_pack_that_added_it() {
    // A later pack adds a valid element to the same set: the dangling one
    // is still the earlier pack's, and located in its file.
    let bundler = overlay(
        "bundler",
        json!({}),
        &[(
            "patches/data/items.json",
            "{\n  \"2\": {\"bundle\": {\"$add\": [99]}}\n}",
        )],
    );
    let later = overlay(
        "later",
        json!({"load_after": ["bundler"]}),
        &[(
            "patches/data/items.json",
            r#"{"2": {"bundle": {"$add": [1]}}}"#,
        )],
    );
    let (result, sources) = load_with(vec![bundler, later]);
    let report = result.expect_err("refused");
    let [error] = report.errors.as_slice() else {
        panic!("one dangling reference: {report:?}")
    };
    assert!(
        matches!(&*error.kind, KitPackErrorKind::Constraint(Violation::DanglingRef { key, .. }) if key.as_int() == Some(99)),
        "{error:?}"
    );
    assert_eq!(error.pack.as_ref().map(|p| p.as_str()), Some("bundler"));
    assert_eq!(error.pointer(), "/2/bundle");
    assert!(
        report
            .render(&sources)
            .contains("bundler/patches/data/items.json:2:19"),
        "{}",
        report.render(&sources)
    );
}

#[test]
fn check_reports_eager_and_lazy_errors_once_each() {
    let files = [
        ("patches/data/items.json", r#"{"2": {"price": "x"}}"#),
        (
            "patches/maps/cave.json",
            r#"{"tiles": {"cells": [[5, 0, 1]]}}"#,
        ),
        ("patches/maps/field.json", r#"{"palette": "x"}"#),
    ];
    let (result, _) = load_with(vec![overlay("mixed", json!({}), &files)]);
    let loaded = result.expect_err("refused");
    let mut sources = SourceMap::new();
    let root = open(root_source(), &mut sources);
    let mixed = open(overlay("mixed", json!({}), &files), &mut sources);
    let checked = check(
        &content_spec(),
        &[&root, &mixed],
        &LoadOptions::default(),
        &mut sources,
    );
    let kinds = |r: &Report| -> Vec<String> {
        r.errors
            .iter()
            .map(|e| match &*e.kind {
                KitPackErrorKind::Patch(k) => format!("{k:?}"),
                other => format!("{other:?}"),
            })
            .collect()
    };
    assert_eq!(kinds(&loaded), ["WrongType(Integer)", "WrongType(Integer)"]);
    assert_eq!(
        kinds(&checked),
        [
            "WrongType(Integer)",
            "WrongType(Integer)",
            "CellOutOfBounds"
        ],
        "the base-dependent lazy error too, and the shape error once"
    );
}

#[test]
fn unknown_members_are_located_at_the_member() {
    for (body, pointer) in [
        (r#"{"2": {"cost": 1}}"#, "/2/cost"),
        (r#"{"2": {"$drop": true}}"#, "/2/$drop"),
        (r#"{"$purge": [2]}"#, "/$purge"),
    ] {
        let bad = overlay("bad", json!({}), &[("patches/data/items.json", body)]);
        let (result, _) = load_with(vec![bad]);
        let report = result.expect_err("refused");
        assert_eq!(report.errors.len(), 1, "{body}");
        assert_eq!(report.errors[0].pointer(), pointer, "{body}");
    }
}
