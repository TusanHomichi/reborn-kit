//! Branches of diffing and applying that the laws reach only by chance:
//! one-sided table resizes, nullable and union arms, grids that keep their
//! height, table order, history bookkeeping, read-only fields carried
//! through a union, a fixed table resized inside a whole replacement, and
//! the members of a dependency cycle.

mod common;

use common::*;
use kit_pack::compose::{ComposeError, DocPatch, DocWire, Pack, decode_doc, diff_doc};
use kit_pack::error::{PatchErrorKind, Seg};
use kit_pack::key::KeyTy;
use kit_pack::patch::Patch;
use kit_pack::ty::{DocSpec, Extras, FieldDef, Layout, Order, PackSpec, Rows, Ty, validate_spec};
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};

fn one_doc(root: Ty) -> PackSpec {
    let spec = PackSpec {
        docs: BTreeMap::from([(
            "d".to_owned(),
            DocSpec {
                root,
                floats: lenient(),
                layout: Layout::File,
                extras: Extras::Refuse,
            },
        )]),
        budgets: Vec::new(),
    };
    validate_spec(&spec).expect("valid spec");
    spec
}

fn node(spec: &PackSpec, name: &str, v: Value) -> kit_pack::node::Node {
    decode_doc(&spec.docs[name], &DocWire::File(v)).expect("decodes")
}

fn diffed(spec: &PackSpec, name: &str, base: &Value, x: &Value) -> Option<DocPatch> {
    let doc = &spec.docs[name];
    diff_doc(
        doc,
        &node(spec, name, base.clone()),
        &node(spec, name, x.clone()),
        &caps(true),
    )
    .expect("expressible")
}

/// Asserts the diff of `base` to `x` has `shape` and reproduces `x`.
fn law(spec: &PackSpec, name: &str, base: &Value, x: &Value, shape: fn(&Patch) -> bool) {
    let Some(DocPatch::File(p)) = diffed(spec, name, base, x) else {
        panic!("a file patch");
    };
    assert!(shape(&p), "{p:?}");
    let (b, want) = (node(spec, name, base.clone()), node(spec, name, x.clone()));
    assert_eq!(roundtrip_doc(spec, name, &b, &want, true), want);
}

fn growable(add: bool, delete: bool) -> PackSpec {
    one_doc(table(
        None,
        KeyTy::int(2),
        keyed("id", Order::Stable),
        Rows::Uniform(strukt(vec![("v", FieldDef::req(int(0, 9)))])),
        add,
        delete,
    ))
}

#[test]
fn a_table_that_only_grows_or_only_shrinks_refuses_the_other_way() {
    let base = json!([{"id": 1, "v": 1}, {"id": 2, "v": 2}]);
    let grown = json!([{"id": 1, "v": 1}, {"id": 2, "v": 2}, {"id": 3, "v": 3}]);
    let shrunk = json!([{"id": 1, "v": 1}]);
    let none = BTreeSet::new();
    let refuses = |spec: &PackSpec, x: &Value| {
        let doc = &spec.docs["d"];
        let err = diff_doc(
            doc,
            &node(spec, "d", base.clone()),
            &node(spec, "d", x.clone()),
            &none,
        )
        .expect_err("forbidden");
        assert_eq!(err.kind, PatchErrorKind::ForbiddenResize);
        let pack = Pack {
            docs: BTreeMap::from([("d".to_owned(), node(spec, "d", base.clone()))]),
        };
        let m = file_mod("a", &[], vec![("d", json!({"$replace": x}))]);
        assert_eq!(
            kind_of(run(spec, &pack, &[m])),
            PatchErrorKind::ForbiddenResize
        );
    };
    let grows = growable(true, false);
    law(&grows, "d", &base, &grown, |p| matches!(p, Patch::Table(_)));
    refuses(&grows, &shrunk);
    let shrinks = growable(false, true);
    law(&shrinks, "d", &base, &shrunk, |p| {
        matches!(p, Patch::Table(_))
    });
    refuses(&shrinks, &grown);
}

#[test]
fn a_nullable_value_is_set_to_null_written_whole_from_null_or_edited_in_place() {
    let spec = spec(lenient());
    let base = monsters_base(lenient());
    let with = |trigger: Value| {
        let mut v = base.clone();
        v["monsters"]["slime"]["trigger"] = trigger;
        v
    };
    let slime = |p: &Patch| -> Option<Patch> {
        let Patch::Fields(top) = p else { return None };
        let Patch::Table(t) = &top["monsters"] else {
            return None;
        };
        let Patch::Fields(row) = t.edits.values().next()? else {
            return None;
        };
        row.get("trigger").cloned()
    };
    let nulled = with(Value::Null);
    let Some(DocPatch::File(p)) = diffed(&spec, "monsters", &base, &nulled) else {
        panic!("patch");
    };
    assert_eq!(
        slime(&p),
        Some(Patch::Set(kit_pack::node::Node::Prim(Value::Null)))
    );
    law(&spec, "monsters", &base, &nulled, |_| true);

    let restored = with(json!({"kind": "after_turns", "turns": 3}));
    let Some(DocPatch::File(p)) = diffed(&spec, "monsters", &nulled, &restored) else {
        panic!("patch");
    };
    assert!(matches!(slime(&p), Some(Patch::Replace(_))), "{p:?}");
    law(&spec, "monsters", &nulled, &restored, |_| true);

    let edited = with(json!({"kind": "hp_at_or_below_pct", "pct": 25}));
    let Some(DocPatch::File(p)) = diffed(&spec, "monsters", &base, &edited) else {
        panic!("patch");
    };
    assert!(
        matches!(slime(&p), Some(Patch::Fields(f)) if f.contains_key("pct")),
        "{p:?}"
    );
    law(&spec, "monsters", &base, &edited, |_| true);

    let switched = with(json!({"kind": "on_defeat"}));
    let Some(DocPatch::File(p)) = diffed(&spec, "monsters", &base, &switched) else {
        panic!("patch");
    };
    assert!(matches!(slime(&p), Some(Patch::Replace(_))), "{p:?}");
    law(&spec, "monsters", &base, &switched, |_| true);
}

#[test]
fn a_grid_of_the_same_height_but_another_width_is_written_whole() {
    let spec = spec(lenient());
    let base = monsters_base(lenient());
    let mut narrower = base.clone();
    narrower["monsters"]["slime"]["arena"] = json!([[0, 0], [0, 1]]);
    let Some(DocPatch::File(Patch::Fields(top))) = diffed(&spec, "monsters", &base, &narrower)
    else {
        panic!("patch");
    };
    let Patch::Table(t) = &top["monsters"] else {
        panic!("table");
    };
    let Some(Patch::Fields(row)) = t.edits.values().next() else {
        panic!("row");
    };
    assert!(matches!(row["arena"], Patch::Replace(_)), "{row:?}");
    law(&spec, "monsters", &base, &narrower, |_| true);

    let mut one_cell = base.clone();
    one_cell["monsters"]["slime"]["arena"] = json!([[0, 0, 0], [0, 2, 0]]);
    law(&spec, "monsters", &base, &one_cell, |_| true);
}

#[test]
fn a_stable_table_is_patched_sparsely_only_while_its_order_is_kept() {
    let spec = spec(lenient());
    let base = items_base();
    let mut appended = base.clone();
    appended
        .as_array_mut()
        .expect("array")
        .push(json!({"id": 9, "name": "Rope", "price": 4}));
    law(&spec, "items", &base, &appended, |p| {
        matches!(p, Patch::Table(_))
    });
    let mut dropped = base.clone();
    dropped.as_array_mut().expect("array").remove(1);
    law(&spec, "items", &base, &dropped, |p| {
        matches!(p, Patch::Table(_))
    });

    let reordered = json!([base[2], base[0], base[1]]);
    law(&spec, "items", &base, &reordered, |p| {
        matches!(p, Patch::Replace(_))
    });
    let mut inserted = base.clone();
    inserted
        .as_array_mut()
        .expect("array")
        .insert(0, json!({"id": 9, "name": "Rope", "price": 4}));
    law(&spec, "items", &base, &inserted, |p| {
        matches!(p, Patch::Replace(_))
    });
}

#[test]
fn history_counts_every_kind_of_entry_and_forgets_one_document_at_a_time() {
    let spec = spec(lenient());
    let pack = pack_of(
        &spec,
        vec![
            ("items", items_base()),
            ("monsters", monsters_base(lenient())),
        ],
    );
    // One deleted key, one added key, one removed and one added set element
    // in `items`; one deleted key in `monsters`.
    let m = file_mod(
        "a",
        &[],
        vec![
            (
                "items",
                json!({
                    "$delete": [3],
                    "$add": {"9": {"name": "Rope", "price": 4}},
                    "7": {"tags": {"$remove": ["rare"], "$add": ["quest"]}}
                }),
            ),
            ("monsters", json!({"monsters": {"$delete": ["bat"]}})),
        ],
    );
    let mut history = run(&spec, &pack, &[m]).expect("composes").history;
    assert_eq!(history.len(), 5);
    assert!(!history.is_empty());
    history.forget_doc("monsters");
    assert_eq!(history.len(), 4);
    assert_eq!(
        history.deleted_by(&[Seg::Doc("items".into())], &kit_pack::key::Key::int(3)),
        Some(0)
    );
    history.forget_doc("items");
    assert!(history.is_empty());
    assert_eq!(history.len(), 0);
}

fn locked_union() -> PackSpec {
    let inner = || {
        FieldDef::opt(strukt(vec![
            ("v", FieldDef::req(int(0, 9))),
            ("locked", FieldDef::opt(int(0, 9)).read_only()),
        ]))
    };
    one_doc(strukt(vec![(
        "u",
        FieldDef::req(union(
            "kind",
            vec![
                ("a", vec![("inner", inner())]),
                ("c", vec![("inner", inner())]),
            ],
        )),
    )]))
}

#[test]
fn a_union_replaced_with_the_same_variant_keeps_read_only_fields_and_another_drops_them() {
    let spec = locked_union();
    let pack = Pack {
        docs: BTreeMap::from([(
            "d".to_owned(),
            node(
                &spec,
                "d",
                json!({"u": {"kind": "a", "inner": {"v": 1, "locked": 5}}}),
            ),
        )]),
    };
    let replace = |kind: &str| {
        file_mod(
            "m",
            &[],
            vec![(
                "d",
                json!({"u": {"$replace": {"kind": kind, "inner": {"v": 2}}}}),
            )],
        )
    };
    let same = run(&spec, &pack, &[replace("a")]).expect("composes");
    assert_eq!(
        doc_value(&spec, &same, "d"),
        json!({"u": {"kind": "a", "inner": {"v": 2, "locked": 5}}})
    );
    let other = run(&spec, &pack, &[replace("c")]).expect("composes");
    assert_eq!(
        doc_value(&spec, &other, "d"),
        json!({"u": {"kind": "c", "inner": {"v": 2}}})
    );
}

#[test]
fn a_fixed_table_inside_a_whole_replacement_keeps_its_size() {
    let spec = one_doc(strukt(vec![
        ("name", FieldDef::req(s(8))),
        (
            "slots",
            FieldDef::req(table(
                None,
                KeyTy::int(2),
                keyed("id", Order::Stable),
                Rows::Uniform(strukt(vec![("v", FieldDef::req(int(0, 9)))])),
                false,
                false,
            )),
        ),
    ]));
    let base = json!({"name": "a", "slots": [{"id": 1, "v": 1}, {"id": 2, "v": 2}]});
    let pack = Pack {
        docs: BTreeMap::from([("d".to_owned(), node(&spec, "d", base))]),
    };
    let replace = |slots: Value| {
        file_mod(
            "m",
            &[],
            vec![("d", json!({"$replace": {"name": "b", "slots": slots}}))],
        )
    };
    let grown = replace(json!([{"id": 1, "v": 1}, {"id": 2, "v": 2}, {"id": 3, "v": 3}]));
    assert_eq!(
        kind_of(run(&spec, &pack, &[grown])),
        PatchErrorKind::ForbiddenResize
    );
    let shrunk = replace(json!([{"id": 1, "v": 1}]));
    assert_eq!(
        kind_of(run(&spec, &pack, &[shrunk])),
        PatchErrorKind::ForbiddenResize
    );
    let same = replace(json!([{"id": 1, "v": 4}, {"id": 2, "v": 2}]));
    let out = run(&spec, &pack, &[same]).expect("same keys");
    assert_eq!(
        doc_value(&spec, &out, "d"),
        json!({"name": "b", "slots": [{"id": 1, "v": 4}, {"id": 2, "v": 2}]})
    );
}

#[test]
fn a_dependency_cycle_names_the_mods_that_cannot_load() {
    let spec = spec(lenient());
    let pack = pack_of(&spec, vec![("items", items_base())]);
    let mods = [
        file_mod("a", &[], vec![]),
        file_mod("b", &["c"], vec![]),
        file_mod("c", &["b"], vec![]),
        file_mod("d", &["a"], vec![]),
    ];
    match run(&spec, &pack, &mods) {
        Err(ComposeError::DependencyCycle(members)) => assert_eq!(members, ["b", "c"]),
        other => panic!("{other:?}"),
    }
}
