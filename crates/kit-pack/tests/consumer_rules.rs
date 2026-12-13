//! Issue #1: what a game checked by hand after composing, the kit now
//! states or runs itself: row counts of every composed table, byte budgets
//! over nested tables and across tables, and the game's own rules. Each
//! failure is located in the file an author fixes and blamed on the pack
//! that wrote what failed, at every place documents compose (load, lazy
//! compose, check and reload).

mod support;

use kit_diag::SourceMap;
use kit_pack::compose::Provenance;
use kit_pack::constraints::Violation;
use kit_pack::content::ContentSpec;
use kit_pack::discovery::open_pack;
use kit_pack::error::Seg;
use kit_pack::key::{Atom, KeyTy};
use kit_pack::loader::{Content, Finding, LoadOptions, Reloaded, Rule, RuleCx, check, load};
use kit_pack::node::Node;
use kit_pack::report::{KitPackError, KitPackErrorKind, Report};
use kit_pack::source::{DirectorySource, MemorySource, PackSource, RelPath};
use kit_pack::ty::{
    Budget, BudgetPart, Encoding, FieldDef, PackSpec, Rows, SpecProblem, StructTy, TableSpec, Ty,
    validate_spec,
};
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::fs;
use std::path::Path;
use std::sync::Arc;
use support::*;

fn str_ty(max_chars: u32) -> Ty {
    Ty::Str {
        max_chars,
        charset: None,
    }
}

fn root_table<'p>(pack: &'p mut PackSpec, doc: &str) -> &'p mut TableSpec {
    match &mut pack.docs.get_mut(doc).expect("doc").root {
        Ty::Table(t) => t,
        other => panic!("{other:?}"),
    }
}

fn row_fields(t: &mut TableSpec) -> &mut BTreeMap<String, FieldDef> {
    match &mut t.rows {
        Rows::Uniform(Ty::Struct(st)) => &mut st.fields,
        other => panic!("{other:?}"),
    }
}

fn spawns(pack: &mut PackSpec) -> &mut TableSpec {
    let Ty::Struct(map) = &mut pack.docs.get_mut("maps").expect("maps").root else {
        panic!("maps is a struct")
    };
    match &mut map.fields.get_mut("spawns").expect("spawns").ty {
        Ty::Table(t) => t,
        other => panic!("{other:?}"),
    }
}

/// The test game, without codecs, after `edit`.
fn spec_with(edit: impl FnOnce(&mut PackSpec)) -> ContentSpec {
    let mut pack = pack_spec();
    edit(&mut pack);
    ContentSpec::builder(pack)
        .file("items", "data/items.json")
        .merged_dir("dialogue", "data/dialogue", "json")
        .each_file("maps", "maps", "json")
        .lazy("maps")
        .build()
        .expect("valid spec")
}

fn run(spec: &ContentSpec, options: &LoadOptions, overlays: Vec<MemorySource>) -> LoadRun {
    let mut sources = SourceMap::new();
    let mut packs = vec![open(root_source(), &mut sources)];
    packs.extend(overlays.into_iter().map(|o| open(o, &mut sources)));
    let refs: Vec<_> = packs.iter().collect();
    let result = load(spec, &refs, options, &mut sources);
    let checked = check(spec, &refs, options, &mut sources);
    LoadRun {
        result,
        checked,
        sources,
    }
}

struct LoadRun {
    result: Result<Content, Report>,
    checked: Report,
    sources: SourceMap,
}

/// Each error as its message, blamed pack and `label/path:line:col`.
fn seen(report: &Report, sources: &SourceMap) -> Vec<(String, Option<String>, Option<String>)> {
    report.errors.iter().map(|e| seen_one(e, sources)).collect()
}

fn seen_one(e: &KitPackError, sources: &SourceMap) -> (String, Option<String>, Option<String>) {
    let at = e.at.as_ref().and_then(|at| {
        let file = sources.file(at.file)?;
        let (line, col) = kit_diag::line_col(&file.text, at.span.start);
        Some(format!("{}/{}:{line}:{col}", file.source_label, file.path))
    });
    (
        e.kind.to_string(),
        e.pack.as_ref().map(|p| p.as_str().to_owned()),
        at,
    )
}

fn row_count(e: &KitPackError) -> (Vec<Seg>, usize) {
    match &*e.kind {
        KitPackErrorKind::Constraint(Violation::RowCount { at, rows, .. }) => (at.clone(), *rows),
        other => panic!("{other:?}"),
    }
}

fn some(s: &str) -> Option<String> {
    Some(s.to_owned())
}

#[test]
fn a_table_with_too_many_or_too_few_rows_is_refused_and_blamed() {
    let spec = spec_with(|p| {
        let items = root_table(p, "items");
        items.min_rows = 2;
        items.max_rows = Some(3);
    });
    assert!(
        run(&spec, &LoadOptions::default(), Vec::new())
            .result
            .is_ok()
    );
    let adds = overlay(
        "adds",
        json!({}),
        &[(
            "patches/data/items.json",
            "{\"$add\": {\"4\": {\"name\": \"Oil\", \"price\": 1}}}",
        )],
    );
    let r = run(&spec, &LoadOptions::default(), vec![adds]);
    let report = r.result.expect_err("four rows");
    assert_eq!(
        row_count(&report.errors[0]),
        (vec![Seg::Doc("items".into())], 4)
    );
    assert_eq!(
        seen(&report, &r.sources),
        [(
            "the table has 4 rows, not 2 to 3".to_owned(),
            some("adds"),
            some("adds/patches/data/items.json:1:1")
        )]
    );
    assert_eq!(seen(&r.checked, &r.sources), seen(&report, &r.sources));
    let cuts = overlay(
        "cuts",
        json!({}),
        &[("patches/data/items.json", "{\"$delete\": [1, 2]}")],
    );
    let r = run(&spec, &LoadOptions::default(), vec![cuts]);
    let report = r.result.expect_err("one row");
    assert_eq!(
        seen(&report, &r.sources),
        [(
            "the table has 1 row, not 2 to 3".to_owned(),
            some("cuts"),
            some("cuts/patches/data/items.json:1:1")
        )]
    );
}

#[test]
fn a_nested_table_s_count_is_checked_in_each_row_of_a_lazy_document() {
    let spec = spec_with(|p| {
        let spawns = spawns(p);
        spawns.min_rows = 1;
        spawns.max_rows = Some(1);
    });
    let two = overlay(
        "two",
        json!({}),
        &[(
            "patches/maps/cave.json",
            "{\"spawns\": {\"$replace\": {\"a\": {\"x\": 1}, \"b\": {\"x\": 2}}}}",
        )],
    );
    let mut r = run(&spec, &LoadOptions::default(), vec![two]);
    let mut content = r.result.expect("maps wait");
    let report = content
        .doc("maps/cave.json", &mut r.sources)
        .expect_err("two spawns");
    let at = vec![
        Seg::Doc("maps/cave.json".into()),
        Seg::Field("spawns".into()),
    ];
    assert_eq!(row_count(&report.errors[0]), (at, 2));
    assert_eq!(
        seen(&report, &r.sources),
        [(
            "the table has 2 rows, not 1".to_owned(),
            some("two"),
            some("two/patches/maps/cave.json:1:12")
        )]
    );
    assert_eq!(seen(&r.checked, &r.sources), seen(&report, &r.sources));
    // A map without the optional table has no table to count.
    content
        .doc("maps/field.json", &mut r.sources)
        .expect("no spawns");
}

fn notes_table(max_rows: Option<u32>) -> Ty {
    Ty::Table(Box::new(TableSpec {
        name: None,
        key: KeyTy::str(8),
        encoding: Encoding::MapObject,
        rows: Rows::Uniform(Ty::Struct(StructTy::of(vec![(
            "text",
            FieldDef::req(str_ty(32)),
        )]))),
        add: true,
        delete: true,
        min_rows: 0,
        max_rows,
    }))
}

#[test]
fn a_table_inside_each_row_is_counted_row_by_row() {
    let spec = spec_with(|p| {
        row_fields(root_table(p, "items"))
            .insert("notes".into(), FieldDef::opt(notes_table(Some(1))));
    });
    let two = overlay(
        "two",
        json!({}),
        &[(
            "patches/data/items.json",
            r#"{"3": {"notes": {"$replace": {"a": {"text": "x"}, "b": {"text": "y"}}}}}"#,
        )],
    );
    let r = run(&spec, &LoadOptions::default(), vec![two]);
    let report = r.result.expect_err("two notes");
    let item = Seg::Key(kit_pack::key::Key(vec![Atom::Int(3)]));
    let at = vec![Seg::Doc("items".into()), item, Seg::Field("notes".into())];
    assert_eq!(row_count(&report.errors[0]), (at, 2));
    assert_eq!(
        seen(&report, &r.sources),
        [(
            "the table has 2 rows, not 0 to 1".to_owned(),
            some("two"),
            some("two/patches/data/items.json:1:17")
        )]
    );
}

/// A pack that only edits a field inside a row changes no count, so the
/// count is the pack's that last wrote the whole table or, over the limit,
/// added a row (under it, deleted one), even loading earlier.
#[test]
fn a_row_count_is_blamed_on_the_rows_written_not_on_a_later_edit() {
    let bounded = |min_rows, max_rows| {
        spec_with(|p| {
            let items = root_table(p, "items");
            items.min_rows = min_rows;
            items.max_rows = max_rows;
            row_fields(items).insert("notes".into(), FieldDef::opt(notes_table(None)));
        })
    };
    const ROW: &str = r#"{"name": "N", "price": 1}"#;
    let item = |id: u32| format!(r#"{{"id": {id}, "name": "N", "price": 1}}"#);
    let table = |ids: &[u32]| {
        let rows: Vec<String> = ids.iter().map(|&id| item(id)).collect();
        format!(r#"{{"$replace": [{}]}}"#, rows.join(", "))
    };
    // (spec, first's patch, later's patch, message, the pack blamed)
    let cases = [
        // An addition, then an edit inside a row.
        (
            bounded(2, Some(3)),
            format!(r#"{{"$add": {{"4": {ROW}}}}}"#),
            r#"{"3": {"price": 2}}"#.to_owned(),
            "the table has 4 rows, not 2 to 3",
            "first",
        ),
        // An addition, then an addition to a table inside the added row.
        (
            bounded(0, Some(3)),
            r#"{"$add": {"4": {"name": "N", "price": 1, "notes": {"a": {"text": "x"}}}}}"#
                .to_owned(),
            r#"{"4": {"notes": {"$add": {"b": {"text": "y"}}}}}"#.to_owned(),
            "the table has 4 rows, not 0 to 3",
            "first",
        ),
        // Two additions, then a deletion that leaves it over.
        (
            bounded(0, Some(3)),
            format!(r#"{{"$add": {{"4": {ROW}, "5": {ROW}}}}}"#),
            r#"{"$delete": [2]}"#.to_owned(),
            "the table has 4 rows, not 0 to 3",
            "first",
        ),
        // Two deletions, then an addition that leaves it under.
        (
            bounded(3, None),
            r#"{"$delete": [1, 2]}"#.to_owned(),
            format!(r#"{{"$add": {{"4": {ROW}}}}}"#),
            "the table has 2 rows, fewer than 3",
            "first",
        ),
        // The whole table replaced, then an edit inside a row.
        (
            bounded(0, Some(3)),
            table(&[1, 2, 3, 4]),
            r#"{"1": {"price": 2}}"#.to_owned(),
            "the table has 4 rows, not 0 to 3",
            "first",
        ),
        // The whole table replaced, then a deletion that leaves it over.
        (
            bounded(0, Some(3)),
            table(&[1, 2, 3, 4, 5]),
            r#"{"$delete": [5]}"#.to_owned(),
            "the table has 4 rows, not 0 to 3",
            "first",
        ),
        // An addition within bounds, then a replacement over them.
        (
            bounded(0, Some(4)),
            format!(r#"{{"$add": {{"4": {ROW}}}}}"#),
            table(&[1, 2, 3, 4, 5]),
            "the table has 5 rows, not 0 to 4",
            "later",
        ),
        // A deletion within bounds, then a replacement under them.
        (
            bounded(2, None),
            r#"{"$delete": [3]}"#.to_owned(),
            table(&[1]),
            "the table has 1 row, fewer than 2",
            "later",
        ),
    ];
    for (spec, first, later, message, blamed) in cases {
        let packs = vec![
            overlay("first", json!({}), &[("patches/data/items.json", &first)]),
            overlay(
                "later",
                json!({"load_after": ["first"]}),
                &[("patches/data/items.json", &later)],
            ),
        ];
        let r = run(&spec, &LoadOptions::default(), packs);
        let report = r.result.expect_err(message);
        assert_eq!(
            seen(&report, &r.sources),
            [(
                message.to_owned(),
                some(blamed),
                Some(format!("{blamed}/patches/data/items.json:1:1"))
            )],
            "{first} then {later}"
        );
    }
}

/// A count no pack moved the wrong way is the base's: a pack that deleted
/// a row from a table already over its limit, an in-row edit, or equal
/// row additions and deletions blame no pack and point to the root's base.
#[test]
fn a_count_the_base_holds_is_blamed_on_no_pack() {
    let bounded = |min_rows, max_rows| {
        spec_with(|p| {
            let items = root_table(p, "items");
            items.min_rows = min_rows;
            items.max_rows = max_rows;
        })
    };
    const ROW: &str = r#"{"name": "N", "price": 1}"#;
    let alone = run(&bounded(0, Some(1)), &LoadOptions::default(), Vec::new());
    let trim = overlay(
        "trim",
        json!({}),
        &[("patches/data/items.json", r#"{"$delete": [3]}"#)],
    );
    let trimmed = run(&bounded(0, Some(1)), &LoadOptions::default(), vec![trim]);
    let in_row_edit = overlay(
        "edit",
        json!({}),
        &[("patches/data/items.json", r#"{"3": {"price": 2}}"#)],
    );
    let edited = run(
        &bounded(0, Some(1)),
        &LoadOptions::default(),
        vec![in_row_edit],
    );
    let add4 = overlay(
        "a",
        json!({}),
        &[(
            "patches/data/items.json",
            &format!(r#"{{"$add": {{"4": {ROW}}}}}"#),
        )],
    );
    let del4 = overlay(
        "b",
        json!({"load_after": ["a"]}),
        &[("patches/data/items.json", r#"{"$delete": [4]}"#)],
    );
    let same_row_cancel = run(
        &bounded(0, Some(2)),
        &LoadOptions::default(),
        vec![add4.clone(), del4],
    );
    let del3 = overlay(
        "b",
        json!({"load_after": ["a"]}),
        &[("patches/data/items.json", r#"{"$delete": [3]}"#)],
    );
    let equal_moves_over = run(
        &bounded(0, Some(2)),
        &LoadOptions::default(),
        vec![add4, del3],
    );
    let cases = [
        (alone, "the table has 3 rows, not 0 to 1"),
        (trimmed, "the table has 2 rows, not 0 to 1"),
        (edited, "the table has 3 rows, not 0 to 1"),
        (same_row_cancel, "the table has 3 rows, not 0 to 2"),
        (equal_moves_over, "the table has 3 rows, not 0 to 2"),
    ];
    for (r, msg) in cases {
        let report = r.result.expect_err(msg);
        assert_eq!(
            seen(&report, &r.sources),
            [(msg.to_owned(), None, some("root/data/items.json:1:1"))]
        );
    }

    let del_first = overlay(
        "a",
        json!({}),
        &[("patches/data/items.json", r#"{"$delete": [3]}"#)],
    );
    let add_different = overlay(
        "b",
        json!({"load_after": ["a"]}),
        &[(
            "patches/data/items.json",
            &format!(r#"{{"$add": {{"4": {ROW}}}}}"#),
        )],
    );
    let r = run(
        &bounded(4, None),
        &LoadOptions::default(),
        vec![del_first, add_different],
    );
    let report = r.result.expect_err("under min");
    assert_eq!(
        seen(&report, &r.sources),
        [(
            "the table has 3 rows, fewer than 4".to_owned(),
            None,
            some("root/data/items.json:1:1")
        )]
    );
}

/// An addition followed by a deletion at the same row path (or equal
/// additions and deletions on different rows after a table replacement)
/// neither takes nor steals row-count blame, and a whole-row replacement
/// keeps the row addition's blame.
#[test]
fn undone_row_additions_and_deletions_do_not_steal_row_count_blame() {
    let bounded = |min_rows, max_rows| {
        spec_with(|p| {
            let items = root_table(p, "items");
            items.min_rows = min_rows;
            items.max_rows = max_rows;
        })
    };
    const ROW: &str = r#"{"name": "N", "price": 1}"#;
    let item = |id: u32| format!(r#"{{"id": {id}, "name": "N", "price": 1}}"#);
    let table = |ids: &[u32]| {
        let rows: Vec<String> = ids.iter().map(|&id| item(id)).collect();
        format!(r#"{{"$replace": [{}]}}"#, rows.join(", "))
    };

    // 1. max_rows = 3: c adds row 5, a adds row 4, b deletes row 4 -> blame c.
    let c = overlay(
        "c",
        json!({}),
        &[(
            "patches/data/items.json",
            &format!(r#"{{"$add": {{"5": {ROW}}}}}"#),
        )],
    );
    let a = overlay(
        "a",
        json!({"load_after": ["c"]}),
        &[(
            "patches/data/items.json",
            &format!(r#"{{"$add": {{"4": {ROW}}}}}"#),
        )],
    );
    let b = overlay(
        "b",
        json!({"load_after": ["a"]}),
        &[("patches/data/items.json", r#"{"$delete": [4]}"#)],
    );
    let r = run(&bounded(0, Some(3)), &LoadOptions::default(), vec![c, a, b]);
    assert_eq!(
        seen(&r.result.expect_err("over max"), &r.sources),
        [(
            "the table has 4 rows, not 0 to 3".to_owned(),
            some("c"),
            some("c/patches/data/items.json:1:1")
        )]
    );

    // 2. min_rows = 3: c deletes row 1, a deletes row 2, b adds row 2 back -> blame c.
    let c = overlay(
        "c",
        json!({}),
        &[("patches/data/items.json", r#"{"$delete": [1]}"#)],
    );
    let a = overlay(
        "a",
        json!({"load_after": ["c"]}),
        &[("patches/data/items.json", r#"{"$delete": [2]}"#)],
    );
    let b = overlay(
        "b",
        json!({"load_after": ["a"]}),
        &[(
            "patches/data/items.json",
            &format!(r#"{{"$add": {{"2": {ROW}}}}}"#),
        )],
    );
    let r = run(&bounded(3, None), &LoadOptions::default(), vec![c, a, b]);
    assert_eq!(
        seen(&r.result.expect_err("under min"), &r.sources),
        [(
            "the table has 2 rows, fewer than 3".to_owned(),
            some("c"),
            some("c/patches/data/items.json:1:1")
        )]
    );

    // 3. max_rows = 3: first replaces table (4 rows), a adds 5, b deletes 1 -> blame first.
    let first = overlay(
        "first",
        json!({}),
        &[("patches/data/items.json", &table(&[1, 2, 3, 4]))],
    );
    let a = overlay(
        "a",
        json!({"load_after": ["first"]}),
        &[(
            "patches/data/items.json",
            &format!(r#"{{"$add": {{"5": {ROW}}}}}"#),
        )],
    );
    let b = overlay(
        "b",
        json!({"load_after": ["a"]}),
        &[("patches/data/items.json", r#"{"$delete": [1]}"#)],
    );
    let r = run(
        &bounded(0, Some(3)),
        &LoadOptions::default(),
        vec![first, a, b],
    );
    assert_eq!(
        seen(&r.result.expect_err("over max after replace"), &r.sources),
        [(
            "the table has 4 rows, not 0 to 3".to_owned(),
            some("first"),
            some("first/patches/data/items.json:1:1")
        )]
    );

    // 4. max_rows = 3: a adds row 4, b replaces row 4 wholesale -> still blame a.
    let a = overlay(
        "a",
        json!({}),
        &[(
            "patches/data/items.json",
            &format!(r#"{{"$add": {{"4": {ROW}}}}}"#),
        )],
    );
    let b = overlay(
        "b",
        json!({"load_after": ["a"]}),
        &[(
            "patches/data/items.json",
            r#"{"4": {"$replace": {"name": "N2", "price": 2}}}"#,
        )],
    );
    let r = run(&bounded(0, Some(3)), &LoadOptions::default(), vec![a, b]);
    assert_eq!(
        seen(
            &r.result.expect_err("over max after row replace"),
            &r.sources
        ),
        [(
            "the table has 4 rows, not 0 to 3".to_owned(),
            some("a"),
            some("a/patches/data/items.json:1:1")
        )]
    );
}

/// Tables reached through a nullable field, a union variant and list items
/// are counted too.
#[test]
fn tables_behind_nullables_unions_and_lists_are_counted() {
    let one = || notes_table(Some(1));
    let page = StructTy::of(vec![("notes", FieldDef::opt(one()))]);
    let kind = Ty::Union(kit_pack::ty::UnionTy {
        kind_field: "kind".into(),
        variants: BTreeMap::from([
            ("plain".to_owned(), StructTy::of(Vec::new())),
            (
                "noted".to_owned(),
                StructTy::of(vec![("notes", FieldDef::opt(one()))]),
            ),
        ]),
    });
    let spec = spec_with(|p| {
        let fields = row_fields(root_table(p, "items"));
        fields.insert("maybe".into(), FieldDef::opt(Ty::Nullable(Box::new(one()))));
        fields.insert(
            "pages".into(),
            FieldDef::opt(Ty::List {
                item: Box::new(Ty::Struct(page)),
                max_items: 4,
            }),
        );
        fields.insert("kind".into(), FieldDef::opt(kind));
    });
    let two = r#"{"a": {"text": "x"}, "b": {"text": "y"}}"#;
    for (field, value, at) in [
        ("maybe", format!(r#"{{"$replace": {two}}}"#), vec![]),
        (
            "pages",
            format!(r#"[{{"notes": {two}}}]"#),
            vec![Seg::Index(0), Seg::Field("notes".into())],
        ),
        (
            "kind",
            format!(r#"{{"$replace": {{"kind": "noted", "notes": {two}}}}}"#),
            vec![Seg::Field("notes".into())],
        ),
    ] {
        let patch = format!(r#"{{"3": {{"{field}": {value}}}}}"#);
        let r = run(
            &spec,
            &LoadOptions::default(),
            vec![overlay(
                "two",
                json!({}),
                &[("patches/data/items.json", &patch)],
            )],
        );
        let report = r.result.expect_err("two notes");
        let mut want = vec![
            Seg::Doc("items".into()),
            Seg::Key(kit_pack::key::Key(vec![Atom::Int(3)])),
            Seg::Field(field.into()),
        ];
        want.extend(at);
        assert_eq!(row_count(&report.errors[0]), (want, 2), "{patch}");
    }
}

#[test]
fn row_bounds_that_cross_are_a_spec_error() {
    let mut pack = pack_spec();
    let items = root_table(&mut pack, "items");
    items.min_rows = 3;
    items.max_rows = Some(2);
    let err = validate_spec(&pack).expect_err("crossed");
    assert_eq!(err.problem, SpecProblem::BadRowCount);
    root_table(&mut pack, "items").max_rows = Some(3);
    validate_spec(&pack).expect("exact count");
}

/// Items carry nested notes and tags; one budget counts item names, the
/// notes' text, the tags and the dialogue lines together.
fn budget_spec(max_bytes: u64) -> ContentSpec {
    spec_with(|p| {
        let jots = TableSpec {
            name: None,
            key: KeyTy::str(8),
            encoding: Encoding::MapObject,
            rows: Rows::Uniform(Ty::List {
                item: Box::new(str_ty(8)),
                max_items: 4,
            }),
            add: true,
            delete: true,
            min_rows: 0,
            max_rows: None,
        };
        let fields = row_fields(root_table(p, "items"));
        fields.insert("notes".into(), FieldDef::opt(notes_table(None)));
        fields.insert(
            "motto".into(),
            FieldDef::opt(Ty::Nullable(Box::new(str_ty(16)))),
        );
        fields.insert("jots".into(), FieldDef::opt(Ty::Table(Box::new(jots))));
        fields.insert("tags".into(), FieldDef::opt(Ty::Set(Box::new(str_ty(8)))));
        p.budgets.push(Budget {
            name: "text".into(),
            parts: vec![
                BudgetPart::field("items", "name", 1),
                BudgetPart {
                    table: "items".into(),
                    path: vec!["notes".into(), "text".into()],
                    per_value: 1,
                },
                BudgetPart::field("items", "tags", 0),
                BudgetPart::field("items", "jots", 0),
                BudgetPart::field("items", "motto", 0),
                BudgetPart::field("dialogue", "text", 2),
            ],
            max_bytes,
        });
    })
}

/// Root: names 4+4+3 plus 1 each, dialogue lines 5+6 plus 2 each.
const ROOT_TEXT: u64 = 14 + 15;

#[test]
fn a_budget_sums_nested_rows_sets_and_several_tables_and_blames_the_writer() {
    assert!(
        run(&budget_spec(ROOT_TEXT), &LoadOptions::default(), Vec::new())
            .result
            .is_ok()
    );
    let notes = overlay(
        "notes",
        json!({}),
        &[(
            "patches/data/items.json",
            "{\"2\": {\"notes\": {\"$replace\": {\"a\": {\"text\": \"frayed\"}}}, \"tags\": {\"$replace\": [\"old\"]}, \"jots\": {\"$replace\": {\"x\": [\"ab\"]}}, \"motto\": \"go\"}}",
        )],
    );
    let lines = overlay(
        "lines",
        json!({"load_after": ["notes"]}),
        &[(
            "patches/data/dialogue/town.json",
            "{\"hello\": {\"text\": [\"Halt.\", \"Who goes?\"]}}",
        )],
    );
    let max = ROOT_TEXT + 7 + 3 + 2 + 2 + 11 - 1;
    let r = run(
        &budget_spec(max),
        &LoadOptions::default(),
        vec![notes, lines],
    );
    let report = r.result.expect_err("over by one");
    let KitPackErrorKind::Constraint(Violation::BudgetExceeded {
        budget,
        total,
        contributors,
        ..
    }) = &*report.errors[0].kind
    else {
        panic!("{report:?}")
    };
    assert_eq!((budget.as_str(), *total), ("text", max + 1));
    let item = |k: i64| Seg::Key(kit_pack::key::Key(vec![Atom::Int(k)]));
    let line = Seg::Key(kit_pack::key::Key(vec![Atom::Str("hello".into())]));
    let mut found: Vec<(Vec<Seg>, u64, Option<&str>)> = contributors
        .iter()
        .map(|c| (c.at.clone(), c.bytes, c.writer.as_deref()))
        .collect();
    found.sort();
    let doc = |d: &str| Seg::Doc(d.to_owned());
    let field = |f: &str| Seg::Field(f.to_owned());
    let note = Seg::Key(kit_pack::key::Key(vec![Atom::Str("a".into())]));
    let mut want = vec![
        (
            vec![doc("dialogue"), line.clone(), field("text"), Seg::Index(0)],
            7,
            Some("lines"),
        ),
        (
            vec![doc("dialogue"), line.clone(), field("text"), Seg::Index(1)],
            11,
            Some("lines"),
        ),
        (
            vec![
                doc("dialogue"),
                Seg::Key(kit_pack::key::Key(vec![Atom::Str("rest".into())])),
                field("text"),
                Seg::Index(0),
            ],
            8,
            None,
        ),
        (vec![doc("items"), item(1), field("name")], 5, None),
        (vec![doc("items"), item(2), field("name")], 5, None),
        (
            vec![doc("items"), item(2), field("notes"), note, field("text")],
            7,
            Some("notes"),
        ),
        (
            vec![
                doc("items"),
                item(2),
                field("tags"),
                Seg::Elem(Atom::Str("old".into())),
            ],
            3,
            Some("notes"),
        ),
        (
            vec![
                doc("items"),
                item(2),
                field("jots"),
                Seg::Key(kit_pack::key::Key(vec![Atom::Str("x".into())])),
                Seg::Index(0),
            ],
            2,
            Some("notes"),
        ),
        (
            vec![doc("items"), item(2), field("motto")],
            2,
            Some("notes"),
        ),
        (vec![doc("items"), item(3), field("name")], 4, None),
    ];
    want.sort();
    assert_eq!(found, want);
    assert_eq!(
        seen(&report, &r.sources),
        [(
            format!("budget `text` needs {} bytes, over its {max}", max + 1),
            some("lines"),
            some("lines/patches/data/dialogue/town.json:1:30")
        )]
    );
}

#[test]
fn a_budget_part_that_reaches_no_strings_is_a_spec_error() {
    for (part, problem) in [
        (
            BudgetPart::field("items", "price", 0),
            SpecProblem::BadBudget,
        ),
        (
            BudgetPart::field("items", "nothing", 0),
            SpecProblem::BadBudget,
        ),
        (
            BudgetPart {
                table: "items".into(),
                path: Vec::new(),
                per_value: 0,
            },
            SpecProblem::BadBudget,
        ),
        (
            BudgetPart::field("nowhere", "name", 0),
            SpecProblem::BadTableName,
        ),
    ] {
        let mut pack = pack_spec();
        pack.budgets.push(Budget {
            name: "b".into(),
            parts: vec![part],
            max_bytes: 1,
        });
        assert_eq!(validate_spec(&pack).expect_err("refused").problem, problem);
    }
    let mut pack = pack_spec();
    pack.budgets.push(Budget {
        name: "empty".into(),
        parts: Vec::new(),
        max_bytes: 1,
    });
    assert_eq!(
        validate_spec(&pack).expect_err("refused").problem,
        SpecProblem::BadBudget
    );
}

/// An item's row must not cost more than 10 when named `Rope`, and a map's
/// name must match its file, and its chest must name an item costing
/// under 15 (read from the eager items).
#[derive(Debug)]
struct HouseRules;

fn text(node: &Node, field: &str) -> Option<Value> {
    match node {
        Node::Struct(m) => match m.get(field)? {
            Node::Prim(v) => Some(v.clone()),
            _ => None,
        },
        _ => None,
    }
}

impl Rule for HouseRules {
    fn check(&self, cx: &RuleCx<'_>) -> Vec<Finding> {
        let mut out = Vec::new();
        match cx.spec {
            "items" => {
                let Node::Table(t) = cx.node else { return out };
                for (key, row) in &t.rows {
                    let cheap = text(row, "price").and_then(|v| v.as_u64()) <= Some(10);
                    if text(row, "name") == Some(json!("Rope")) && !cheap {
                        out.push(Finding {
                            at: vec![Seg::Key(key.clone())],
                            message: "rope costs at most 10".into(),
                        });
                    }
                }
            }
            "maps" => {
                let stem = cx.doc.trim_start_matches("maps/").trim_end_matches(".json");
                if text(cx.node, "name") != Some(json!(stem)) {
                    out.push(Finding {
                        at: vec![Seg::Field("name".into())],
                        message: format!("the map's name is not `{stem}`"),
                    });
                }
                let items = cx.eager("items");
                assert!(items.is_some(), "rules read the eager documents");
                if let (Some(chest), Some(Node::Table(t))) = (text(cx.node, "chest"), items) {
                    let key = kit_pack::key::Key(vec![Atom::Int(chest.as_i64().unwrap_or(0))]);
                    let price = t.rows.get(&key).and_then(|r| text(r, "price"));
                    if price.and_then(|p| p.as_u64()) >= Some(15) {
                        out.push(Finding {
                            at: vec![Seg::Field("chest".into())],
                            message: "chests hold cheap items".into(),
                        });
                    }
                }
            }
            _ => {}
        }
        out
    }
}

fn ruled(provenance: Provenance) -> LoadOptions {
    LoadOptions {
        rules: vec![Arc::new(HouseRules)],
        provenance,
        ..LoadOptions::default()
    }
}

#[test]
fn a_rule_about_a_row_is_blamed_on_the_pack_that_wrote_inside_it() {
    let spec = spec_with(|_| ());
    assert!(
        run(&spec, &ruled(Provenance::On), Vec::new())
            .result
            .is_ok()
    );
    let pricey = overlay(
        "pricey",
        json!({}),
        &[(
            "patches/data/items.json",
            "{\n  \"3\": {\"price\": 21},\n  \"2\": {\"price\": 11}\n}",
        )],
    );
    let r = run(&spec, &ruled(Provenance::On), vec![pricey.clone()]);
    let report = r.result.expect_err("rope too dear");
    assert_eq!(
        seen(&report, &r.sources),
        [(
            "rope costs at most 10".to_owned(),
            some("pricey"),
            some("pricey/patches/data/items.json:3:8")
        )]
    );
    assert_eq!(seen(&r.checked, &r.sources), seen(&report, &r.sources));
    // Without provenance nothing is blamed, and the row is still found in
    // the only patch that spells it.
    let r = run(&spec, &ruled(Provenance::Off), vec![pricey]);
    assert_eq!(
        seen(&r.result.expect_err("still too dear"), &r.sources),
        [(
            "rope costs at most 10".to_owned(),
            None,
            some("pricey/patches/data/items.json:3:8")
        )]
    );
}

#[test]
fn a_rule_over_a_lazy_document_runs_when_it_composes_and_in_check() {
    let spec = spec_with(|_| ());
    let renames = overlay(
        "renames",
        json!({}),
        &[(
            "patches/maps/cave.json",
            "{\"name\": \"grotto\", \"chest\": 3}",
        )],
    );
    let mut r = run(&spec, &ruled(Provenance::On), vec![renames]);
    let mut content = r.result.expect("maps wait");
    let report = content
        .doc("maps/cave.json", &mut r.sources)
        .expect_err("misnamed");
    let want = [
        (
            "the map's name is not `cave`".to_owned(),
            some("renames"),
            some("renames/patches/maps/cave.json:1:10"),
        ),
        (
            "chests hold cheap items".to_owned(),
            some("renames"),
            some("renames/patches/maps/cave.json:1:29"),
        ),
    ];
    assert_eq!(seen(&report, &r.sources), want);
    assert_eq!(seen(&r.checked, &r.sources), want);
    content
        .doc("maps/field.json", &mut r.sources)
        .expect("named after its file");
}

fn write_tree(dir: &Path, src: &dyn PackSource) {
    for path in src.list().expect("list") {
        let full = dir.join(path.as_str());
        fs::create_dir_all(full.parent().expect("parent")).expect("mkdir");
        fs::write(full, src.read(&path).expect("read")).expect("write");
    }
}

#[test]
fn reloading_runs_the_rules_again_on_what_changed_and_what_reads_it() {
    let root_dir = tempfile::tempdir().expect("tempdir");
    let mod_dir = tempfile::tempdir().expect("tempdir");
    write_tree(root_dir.path(), &root_source());
    write_tree(
        mod_dir.path(),
        &overlay(
            "edits",
            json!({}),
            &[
                ("patches/data/items.json", r#"{"2": {"price": 5}}"#),
                ("patches/maps/cave.json", r#"{"chest": 1}"#),
            ],
        ),
    );
    let spec = spec_with(|_| ());
    let options = ruled(Provenance::On);
    let mut sources = SourceMap::new();
    let root = open_pack::<TestExt>(
        Arc::new(DirectorySource::new(root_dir.path())),
        &mut sources,
    )
    .expect("root");
    let edits = open_pack::<TestExt>(Arc::new(DirectorySource::new(mod_dir.path())), &mut sources)
        .expect("overlay");
    let id = edits.manifest.id.clone();
    let mut content = load(&spec, &[&root, &edits], &options, &mut sources).expect("loads");
    content
        .doc("maps/cave.json", &mut sources)
        .expect("a cheap chest");
    let items = RelPath::parse("patches/data/items.json").expect("path");
    fs::write(
        mod_dir.path().join(items.as_str()),
        r#"{"2": {"price": 12}}"#,
    )
    .expect("write");
    let label = mod_dir.path().display().to_string();
    let seen = |report: &Report, sources: &SourceMap| {
        let mut all = seen(report, sources);
        for (_, _, at) in &mut all {
            *at = at.as_ref().map(|at| at.replace(&label, "edits"));
        }
        all
    };
    let report = content
        .reload(&id, &items, &mut sources)
        .expect_err("rope too dear");
    assert_eq!(
        seen(&report, &sources),
        [(
            "rope costs at most 10".to_owned(),
            some("edits"),
            some("edits/patches/data/items.json:1:7")
        )]
    );
    // The composed cave reads the items: an item made dear fails it too.
    fs::write(
        mod_dir.path().join(items.as_str()),
        r#"{"1": {"price": 30}}"#,
    )
    .expect("write");
    let report = content
        .reload(&id, &items, &mut sources)
        .expect_err("the chest is dear now");
    assert_eq!(
        seen(&report, &sources),
        [(
            "chests hold cheap items".to_owned(),
            some("edits"),
            some("edits/patches/maps/cave.json:1:11")
        )]
    );
    fs::write(
        mod_dir.path().join(items.as_str()),
        r#"{"1": {"price": 3}}"#,
    )
    .expect("write");
    assert_eq!(
        content.reload(&id, &items, &mut sources).expect("fine"),
        Reloaded::Recomposed("items".into())
    );
}

#[test]
fn violations_read_as_sentences() {
    let dangling = |deleted_by: Option<&str>| Violation::DanglingRef {
        at: Vec::new(),
        table: "items".into(),
        key: kit_pack::key::Key(vec![Atom::Int(7)]),
        deleted_by: deleted_by.map(str::to_owned),
    };
    let count = |rows, max| Violation::RowCount {
        at: Vec::new(),
        rows,
        min: 2,
        max,
    };
    let rule = Violation::Rule {
        at: Vec::new(),
        message: "in the rule's words".into(),
    };
    assert_eq!(
        [
            dangling(None),
            dangling(Some("cuts")),
            count(1, None),
            count(3, Some(2)),
            count(5, Some(4)),
            rule,
        ]
        .map(|v| v.to_string()),
        [
            "`items` has no `7`",
            "`items` has no `7` (`cuts` deleted it)",
            "the table has 1 row, fewer than 2",
            "the table has 3 rows, not 2",
            "the table has 5 rows, not 2 to 4",
            "in the rule's words",
        ]
    );
}

#[path = "consumer_rules/budget.rs"]
mod budget;
