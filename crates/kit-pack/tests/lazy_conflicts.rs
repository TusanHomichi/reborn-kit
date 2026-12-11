//! Conflicts between lazy documents' patches are found at `load` without
//! reading a lazy base: unordered writes to one path are refused by the
//! policy when the game starts, ordered ones are intentional, and what
//! needs the base (removing what another pack already removed, shorthand
//! expansions) waits for the document's first request. Hot reload checks a
//! pending document the same way and lists new patch files.

mod support;

use kit_diag::SourceMap;
use kit_pack::compose::Provenance;
use kit_pack::discovery::{OpenPack, open_pack};
use kit_pack::error::PatchErrorKind;
use kit_pack::loader::{Content, FileRole, LoadOptions, Reloaded, check, load};
use kit_pack::provenance::ConflictKind;
use kit_pack::report::{KitPackErrorKind, Report};
use kit_pack::saves::{PresentationPolicy, SaveCause, save_plan};
use kit_pack::source::{DirectorySource, MemorySource, PackSource, RelPath};
use serde_json::{Value, json};
use std::fs;
use std::path::Path;
use std::sync::Arc;
use support::*;

const CAVE_FLAGS: &str = r#"{"name": "cave", "palette": 7, "flags": ["dark"], "tiles": [[3]]}"#;
const CAVE_SPAWNS: &str =
    r#"{"name": "cave", "palette": 7, "spawns": {"bat": {"x": 1}}, "tiles": [[3]]}"#;

fn mount_with(
    options: &LoadOptions,
    overlays: Vec<MemorySource>,
) -> (Result<Content, Report>, Report, SourceMap) {
    mount_on(CAVE_FLAGS, options, overlays)
}

fn mount_on(
    cave: &str,
    options: &LoadOptions,
    overlays: Vec<MemorySource>,
) -> (Result<Content, Report>, Report, SourceMap) {
    let mut sources = SourceMap::new();
    let mut packs = vec![open(
        root_source().with("maps/cave.json", cave),
        &mut sources,
    )];
    for o in overlays {
        packs.push(open(o, &mut sources));
    }
    let refs: Vec<_> = packs.iter().collect();
    let checked = check(&content_spec(), &refs, options, &mut sources);
    let mut fresh = SourceMap::new();
    let mut again = vec![open(root_source().with("maps/cave.json", cave), &mut fresh)];
    for p in &packs[1..] {
        again.push(open_pack(Arc::clone(&p.source), &mut fresh).expect("reopens"));
    }
    let refs: Vec<_> = again.iter().collect();
    let loaded = load(&content_spec(), &refs, options, &mut fresh);
    (loaded, checked, fresh)
}

fn mount(overlays: Vec<MemorySource>) -> (Result<Content, Report>, Report, SourceMap) {
    mount_with(&LoadOptions::default(), overlays)
}

fn cave(id: &str, extra: Value, body: &str) -> MemorySource {
    overlay(id, extra, &[("patches/maps/cave.json", body)])
}

fn root_map_parses(sources: &SourceMap) -> usize {
    sources
        .parse_counts()
        .iter()
        .filter(|((label, path), _)| label == "root" && path.starts_with("maps/"))
        .map(|(_, n)| n)
        .sum()
}

/// `(kind, earlier, later, rendered location)` of every refused conflict.
fn conflicts(report: &Report, sources: &SourceMap) -> Vec<(ConflictKind, String, String, String)> {
    report
        .errors
        .iter()
        .filter_map(|e| match &*e.kind {
            KitPackErrorKind::Conflict {
                kind,
                earlier,
                later,
            } => Some((
                *kind,
                earlier
                    .as_ref()
                    .map(|p| p.as_str().to_owned())
                    .unwrap_or_default(),
                later.as_str().to_owned(),
                e.at.as_ref()
                    .and_then(|at| sources.file(at.file).map(|f| f.path.clone()))
                    .unwrap_or_default(),
            )),
            _ => None,
        })
        .collect()
}

#[test]
fn unordered_writes_to_a_lazy_map_are_refused_at_load_without_reading_it() {
    let a = cave("a", json!({}), r#"{"palette": 8}"#);
    let b = cave("b", json!({}), "{\n  \"palette\": 9\n}");
    let (loaded, checked, sources) = mount(vec![a, b]);
    let report = loaded.expect_err("refused at load");
    assert_eq!(root_map_parses(&sources), 0, "no lazy base was read");
    let expected = vec![(
        ConflictKind::UnorderedFieldConflict,
        "a".to_owned(),
        "b".to_owned(),
        "patches/maps/cave.json".to_owned(),
    )];
    assert_eq!(conflicts(&report, &sources), expected, "{report:?}");
    assert_eq!(report.errors[0].pointer(), "/palette");
    assert!(
        report
            .render(&sources)
            .contains("b/patches/maps/cave.json:2:14")
    );
    assert_eq!(
        checked.errors.len(),
        1,
        "check reports it once: {checked:?}"
    );
}

#[test]
fn ordered_or_identical_writes_load_and_compose() {
    for (extra, value) in [(json!({"load_after": ["a"]}), 9), (json!({}), 8)] {
        let a = cave("a", json!({}), r#"{"palette": 8}"#);
        let b = cave("b", extra, &format!(r#"{{"palette": {value}}}"#));
        let (loaded, checked, mut sources) = mount(vec![a, b]);
        assert!(checked.errors.is_empty(), "{checked:?}");
        let mut content = loaded.expect("loads");
        assert_eq!(root_map_parses(&sources), 0);
        let wire = content
            .doc("maps/cave.json", &mut sources)
            .expect("composes");
        assert!(format!("{wire:?}").contains(&value.to_string()));
        let kinds: Vec<_> = content.conflicts().iter().map(|c| c.kind).collect();
        assert_eq!(kinds.len(), 1, "{kinds:?}");
    }
}

/// `(line, column)` of the first error's location.
fn line_col(report: &Report, sources: &SourceMap) -> (usize, usize) {
    let at = report.errors[0].at.as_ref().expect("located");
    let text = &sources.file(at.file).expect("file").text;
    kit_diag::line_col(text, at.span.start)
}

#[test]
fn deleting_a_row_another_pack_replaced_whole_is_refused_at_load() {
    let a = cave(
        "a",
        json!({}),
        r#"{"spawns": {"bat": {"$replace": {"x": 2}}}}"#,
    );
    let b = cave(
        "b",
        json!({}),
        "{\"spawns\": {\n  \"$delete\": [\"rat\", \"bat\"]}}",
    );
    let (loaded, checked, sources) = mount_on(CAVE_SPAWNS, &LoadOptions::default(), vec![a, b]);
    let report = loaded.expect_err("refused at load");
    assert_eq!(root_map_parses(&sources), 0, "no lazy base was read");
    let expected = vec![(
        ConflictKind::DeleteVsEditHazard,
        "a".to_owned(),
        "b".to_owned(),
        "patches/maps/cave.json".to_owned(),
    )];
    assert_eq!(conflicts(&report, &sources), expected, "{report:?}");
    assert_eq!(report.errors[0].pointer(), "/spawns/$delete/1");
    assert_eq!(
        line_col(&report, &sources),
        (2, 22),
        "the `$delete` element"
    );
    assert_eq!(conflicts(&checked, &sources).len(), 1, "{checked:?}");
}

#[test]
fn adding_a_row_twice_is_refused_at_load_ordered_or_not_identical_or_not() {
    let add = |x: u8| format!("{{\"spawns\": {{\n  \"$add\": {{\"rat\": {{\"x\": {x}}}}}}}}}");
    for (extra, x) in [
        (json!({}), 3),
        (json!({}), 4),
        (json!({"load_after": ["a"]}), 4),
    ] {
        let a = cave("a", json!({}), &add(3));
        let b = cave("b", extra.clone(), &add(x));
        let (loaded, checked, sources) = mount_on(CAVE_SPAWNS, &LoadOptions::default(), vec![a, b]);
        let report = loaded.expect_err("refused at load");
        assert_eq!(root_map_parses(&sources), 0, "no lazy base was read");
        assert_eq!(report.errors.len(), 1, "{extra} {x}: {report:?}");
        let e = &report.errors[0];
        assert!(
            matches!(
                &*e.kind,
                KitPackErrorKind::Patch(PatchErrorKind::AddExisting { added_by: Some(0) })
            ),
            "{extra} {x}: {e:?}"
        );
        assert_eq!(e.pack.as_ref().map(|p| p.as_str()), Some("b"));
        assert_eq!(e.pointer(), "/spawns/$add/rat");
        assert_eq!(line_col(&report, &sources), (2, 19), "the added row");
        assert_eq!(
            checked.errors.len(),
            1,
            "check reports it once: {checked:?}"
        );
    }
    // Without provenance nothing is classified, but the addition still fails.
    let options = LoadOptions {
        provenance: Provenance::Off,
        ..LoadOptions::default()
    };
    let (a, b) = (cave("a", json!({}), &add(3)), cave("b", json!({}), &add(3)));
    let (loaded, _, _) = mount_on(CAVE_SPAWNS, &options, vec![a, b]);
    assert!(loaded.is_err(), "re-adding fails without provenance too");
}

#[test]
fn adding_back_a_row_another_pack_deleted_loads() {
    let a = cave("a", json!({}), r#"{"spawns": {"$delete": ["bat"]}}"#);
    let b = cave(
        "b",
        json!({"load_after": ["a"]}),
        r#"{"spawns": {"$add": {"bat": {"x": 5}}}}"#,
    );
    let (loaded, checked, mut sources) = mount_on(CAVE_SPAWNS, &LoadOptions::default(), vec![a, b]);
    assert!(checked.errors.is_empty(), "{checked:?}");
    let mut content = loaded.expect("loads");
    content
        .doc("maps/cave.json", &mut sources)
        .expect("composes");
}

#[test]
fn removing_what_another_pack_removed_is_left_to_composition() {
    let body = r#"{"flags": {"$remove": ["dark"]}}"#;
    let (loaded, checked, mut sources) =
        mount(vec![cave("a", json!({}), body), cave("b", json!({}), body)]);
    assert!(
        checked.errors.is_empty(),
        "a redundant removal is no hazard: {checked:?}"
    );
    let mut content = loaded.expect("loads");
    content
        .doc("maps/cave.json", &mut sources)
        .expect("composes");
    let kinds: Vec<_> = content.conflicts().iter().map(|c| c.kind).collect();
    assert_eq!(kinds, [ConflictKind::RedundantDelete]);
}

#[test]
fn a_cell_written_by_two_unordered_packs_is_refused_at_load() {
    let a = cave("a", json!({}), r#"{"tiles": {"cells": [[0, 0, 1]]}}"#);
    let b = cave("b", json!({}), r#"{"tiles": {"cells": [[0, 0, 2]]}}"#);
    let (loaded, _, sources) = mount(vec![a, b]);
    let report = loaded.expect_err("refused");
    assert_eq!(conflicts(&report, &sources).len(), 1, "{report:?}");
    assert_eq!(root_map_parses(&sources), 0);
}

#[test]
fn shorthand_writes_need_the_base_and_are_found_on_request() {
    let a = cave("a", json!({}), r#"{"shift": 1}"#);
    let b = cave("b", json!({}), r#"{"shift": 1}"#);
    let (loaded, checked, mut sources) = mount(vec![a, b]);
    let mut content = loaded.expect("a shorthand writes nothing before its base is read");
    let report = content
        .doc("maps/cave.json", &mut sources)
        .expect_err("both packs wrote the palette");
    assert_eq!(conflicts(&report, &sources).len(), 1, "{report:?}");
    assert_eq!(conflicts(&checked, &sources).len(), 1, "{checked:?}");
}

#[test]
fn without_provenance_nothing_is_classified_at_load_or_on_request() {
    let options = LoadOptions {
        provenance: Provenance::Off,
        ..LoadOptions::default()
    };
    let a = cave("a", json!({}), r#"{"palette": 8}"#);
    let b = cave("b", json!({}), r#"{"palette": 9}"#);
    let (loaded, checked, mut sources) = mount_with(&options, vec![a, b]);
    assert!(checked.errors.is_empty(), "{checked:?}");
    let mut content = loaded.expect("loads");
    content
        .doc("maps/cave.json", &mut sources)
        .expect("composes");
}

#[test]
fn a_conflict_in_a_merged_directory_is_located_in_the_file_that_writes_it() {
    let a = overlay(
        "a",
        json!({}),
        &[(
            "patches/data/dialogue/town.json",
            r#"{"hello": {"speaker": "a"}}"#,
        )],
    );
    let b = overlay(
        "b",
        json!({}),
        &[
            (
                "patches/data/dialogue/inn.json",
                r#"{"rest": {"speaker": "b"}}"#,
            ),
            (
                "patches/data/dialogue/town.json",
                "{\"hello\": {\"speaker\": \"b\"}}",
            ),
        ],
    );
    let (loaded, _, sources) = mount(vec![a, b]);
    let report = loaded.expect_err("refused");
    let found = conflicts(&report, &sources);
    assert_eq!(found.len(), 1, "{report:?}");
    assert_eq!(
        found[0].3, "patches/data/dialogue/town.json",
        "not the first file"
    );
    assert_eq!(report.errors[0].pointer(), "/hello/speaker");
}

fn write_tree(dir: &Path, src: &dyn PackSource) {
    for path in src.list().expect("list") {
        let full = dir.join(path.as_str());
        fs::create_dir_all(full.parent().expect("parent")).expect("mkdir");
        fs::write(full, src.read(&path).expect("read")).expect("write");
    }
}

fn open_dir(dir: &Path, sources: &mut SourceMap) -> OpenPack<TestExt> {
    open_pack(Arc::new(DirectorySource::new(dir)), sources).expect("opens")
}

#[test]
fn reloading_a_pending_map_checks_it_as_mount_does_and_lists_new_files() {
    let dirs: Vec<_> = (0..3)
        .map(|_| tempfile::tempdir().expect("tempdir"))
        .collect();
    write_tree(dirs[0].path(), &root_source());
    write_tree(dirs[1].path(), &cave("a", json!({}), r#"{"palette": 8}"#));
    write_tree(
        dirs[2].path(),
        &overlay("b", json!({}), &[("scripts/b.txt", "x")]),
    );
    let mut sources = SourceMap::new();
    let packs: Vec<_> = dirs
        .iter()
        .map(|d| open_dir(d.path(), &mut sources))
        .collect();
    let refs: Vec<_> = packs.iter().collect();
    let mut content = load(
        &content_spec(),
        &refs,
        &LoadOptions::default(),
        &mut sources,
    )
    .expect("loads");
    let b = packs[2].manifest.id.clone();
    let path = RelPath::parse("patches/maps/cave.json").expect("path");
    let new_file = dirs[2].path().join("patches/maps/cave.json");
    fs::create_dir_all(new_file.parent().expect("parent")).expect("mkdir");

    // A shape error and an unordered conflict are refused; nothing changes.
    for (body, conflict) in [(r#"{"palette": "x"}"#, false), (r#"{"palette": 9}"#, true)] {
        fs::write(&new_file, body).expect("write");
        let report = content
            .reload(&b, &path, &mut sources)
            .expect_err("refused");
        assert_eq!(
            !conflicts(&report, &sources).is_empty(),
            conflict,
            "{report:?}"
        );
        assert!(
            content.packs[2].files.iter().all(|f| f.path != path),
            "not listed"
        );
    }

    // A compatible new file is pending, listed, and changes the save plan.
    fs::write(&new_file, r#"{"name": "den"}"#).expect("write");
    let done = content.reload(&b, &path, &mut sources).expect("reloads");
    assert_eq!(done, Reloaded::Pending("maps/cave.json".into()));
    let listed: Vec<_> = content.packs[2]
        .files
        .iter()
        .map(|f| (f.path.as_str().to_owned(), f.role))
        .collect();
    assert_eq!(
        listed,
        [
            ("patches/maps/cave.json".to_owned(), FileRole::Patch),
            ("scripts/b.txt".to_owned(), FileRole::Extra),
        ]
    );
    let plan = save_plan(&content, &PresentationPolicy { patterns: &[] });
    let causes = &plan.affecting.iter().find(|(id, _)| id == &b).expect("b").1;
    assert!(causes.contains(&SaveCause::Patch {
        target: RelPath::parse("maps/cave.json").expect("path"),
    }));
    let again = content.reload(&b, &path, &mut sources).expect("reloads");
    assert_eq!(again, Reloaded::Pending("maps/cave.json".into()));
    assert_eq!(content.packs[2].files.len(), 2, "listed once");
    assert_eq!(root_map_parses(&sources), 0);
    let wire = content
        .doc("maps/cave.json", &mut sources)
        .expect("composes");
    assert!(format!("{wire:?}").contains("den"));
}
