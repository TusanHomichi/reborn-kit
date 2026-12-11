//! Whole replacements: a `$replace` never carries fields a patch may not
//! write, restores them from the replaced value at every depth, obeys the
//! table's add/delete rules, and records the keys it drops or adds.

mod common;

use common::*;
use kit_pack::compose::{
    DocPatch, DocWire, ModInput, Pack, decode_doc, decode_pack, diff_doc, doc_patch_to_wire,
};
use kit_pack::error::{PatchErrorKind, Seg};
use kit_pack::key::{Key, KeyTy};
use kit_pack::patch::Patch;
use kit_pack::provenance::ConflictKind;
use kit_pack::ty::{
    DocSpec, Encoding, Extras, FieldDef, Layout, Order, PackSpec, Rows, SpecProblem, TableSpec, Ty,
    validate_spec,
};
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};

fn items() -> Value {
    json!([
        {"id": 1, "name": "Herb", "price": 10, "sku": 11},
        {"id": 7, "name": "Sword", "price": 300, "sku": 77},
        {"id": 3, "name": "Map", "price": 1, "sku": 33}
    ])
}

fn mentions_sku(v: &Value) -> bool {
    match v {
        Value::Object(o) => o.contains_key("sku") || o.values().any(mentions_sku),
        Value::Array(a) => a.iter().any(mentions_sku),
        _ => false,
    }
}

#[test]
fn a_reorder_is_a_replace_that_keeps_read_only_fields() {
    let spec = spec(lenient());
    let doc = &spec.docs["items"];
    let base = decode_doc(doc, &DocWire::File(items())).unwrap();
    let reordered = json!([items()[2], items()[0], items()[1]]);
    let x = decode_doc(doc, &DocWire::File(reordered.clone())).unwrap();
    let p = diff_doc(doc, &base, &x, &BTreeSet::new()).unwrap().unwrap();
    assert!(matches!(&p, DocPatch::File(Patch::Replace(_))));
    let DocWire::File(wire) = doc_patch_to_wire(doc, &p) else {
        panic!("file doc")
    };
    assert!(
        !mentions_sku(&wire),
        "a patch never holds read-only fields: {wire}"
    );
    let pack = pack_of(&spec, vec![("items", items())]);
    let out = run(&spec, &pack, &[file_mod("a", &[], vec![("items", wire)])]).unwrap();
    assert_eq!(doc_value(&spec, &out, "items"), reordered);
}

#[test]
fn a_reorder_cannot_smuggle_a_read_only_change() {
    let spec = spec(lenient());
    let doc = &spec.docs["items"];
    let base = decode_doc(doc, &DocWire::File(items())).unwrap();
    let mut changed = json!([items()[2], items()[0], items()[1]]);
    changed[2]["sku"] = json!(78);
    let x = decode_doc(doc, &DocWire::File(changed)).unwrap();
    let err = diff_doc(doc, &base, &x, &BTreeSet::new()).unwrap_err();
    assert_eq!(err.kind, PatchErrorKind::UnwritableChanged("sku".into()));
    assert_eq!(err.path, vec![Seg::Key(Key::int(7))]);
}

fn fixed_spec() -> PackSpec {
    let table = TableSpec {
        name: None,
        key: KeyTy::int(2),
        encoding: Encoding::KeyedArray {
            key_fields: vec!["id".into()],
            order: Order::Stable,
        },
        rows: Rows::Uniform(strukt(vec![("v", FieldDef::req(int(0, 9)))])),
        add: false,
        delete: false,
        min_rows: 0,
        max_rows: None,
    };
    let doc = DocSpec {
        root: Ty::Table(Box::new(table)),
        floats: lenient(),
        layout: Layout::File,
        extras: Extras::Refuse,
    };
    let spec = PackSpec {
        docs: BTreeMap::from([("fixed".to_owned(), doc)]),
        budgets: Vec::new(),
    };
    validate_spec(&spec).unwrap();
    spec
}

#[test]
fn a_replace_obeys_the_table_resize_rules() {
    let spec = fixed_spec();
    let doc = &spec.docs["fixed"];
    let base = decode_doc(
        doc,
        &DocWire::File(json!([{"id": 1, "v": 1}, {"id": 2, "v": 2}])),
    )
    .unwrap();
    let swapped = decode_doc(
        doc,
        &DocWire::File(json!([{"id": 2, "v": 2}, {"id": 1, "v": 1}])),
    )
    .unwrap();
    let resized = decode_doc(
        doc,
        &DocWire::File(json!([{"id": 2, "v": 2}, {"id": 3, "v": 1}])),
    )
    .unwrap();
    let none = BTreeSet::new();
    assert!(matches!(
        diff_doc(doc, &base, &swapped, &none),
        Ok(Some(DocPatch::File(Patch::Replace(_))))
    ));
    assert_eq!(
        diff_doc(doc, &base, &resized, &none).unwrap_err().kind,
        PatchErrorKind::ForbiddenResize
    );
    let pack = Pack {
        docs: BTreeMap::from([("fixed".to_owned(), base)]),
    };
    let grow = json!({"$replace": [{"id": 1, "v": 1}, {"id": 2, "v": 2}, {"id": 3, "v": 3}]});
    assert_eq!(
        kind_of(run(
            &spec,
            &pack,
            &[file_mod("a", &[], vec![("fixed", grow)])]
        )),
        PatchErrorKind::ForbiddenResize
    );
    let shrink = json!({"$replace": [{"id": 1, "v": 1}]});
    assert_eq!(
        kind_of(run(
            &spec,
            &pack,
            &[file_mod("a", &[], vec![("fixed", shrink)])]
        )),
        PatchErrorKind::ForbiddenResize
    );
    let swap = json!({"$replace": [{"id": 2, "v": 5}, {"id": 1, "v": 1}]});
    let out = run(&spec, &pack, &[file_mod("a", &[], vec![("fixed", swap)])]).unwrap();
    assert_eq!(
        doc_value(&spec, &out, "fixed"),
        json!([{"id": 2, "v": 5}, {"id": 1, "v": 1}])
    );
}

#[test]
fn keys_a_replace_drops_enter_the_delete_history() {
    let spec = spec(lenient());
    let pack = pack_of(
        &spec,
        vec![("items", items()), ("monsters", monsters_base(lenient()))],
    );
    let replace = file_mod(
        "a",
        &[],
        vec![(
            "items",
            json!({"$replace": [{"id": 1, "name": "Herb", "price": 10}]}),
        )],
    );
    let delete = file_mod("b", &["a"], vec![("items", json!({"$delete": [7]}))]);
    let out = run(&spec, &pack, &[replace.clone(), delete]).unwrap();
    assert!(
        out.conflicts
            .iter()
            .any(|c| c.kind == ConflictKind::RedundantDelete && c.earlier == Some(0))
    );
    assert_eq!(
        doc_value(&spec, &out, "items"),
        json!([{"id": 1, "name": "Herb", "price": 10, "sku": 11}])
    );
    let edit = file_mod("b", &["a"], vec![("items", json!({"7": {"price": 5}}))]);
    assert_eq!(
        kind_of(run(&spec, &pack, &[replace, edit])),
        PatchErrorKind::EditOfDeletedRecord { deleted_by: 0 }
    );
}

#[test]
fn read_only_fields_survive_a_replace_at_any_depth() {
    let spec = spec(lenient());
    let base_doc = monsters_base(lenient());
    let pack = pack_of(&spec, vec![("monsters", base_doc.clone())]);
    let mut rows = base_doc["monsters"].clone();
    rows["slime"].as_object_mut().unwrap().remove("formation");
    rows["slime"]["hp"] = json!(11);
    let m = file_mod(
        "a",
        &[],
        vec![("monsters", json!({"monsters": {"$replace": rows}}))],
    );
    let out = run(&spec, &pack, &[m]).unwrap();
    let slime = monster(&spec, &out, "slime");
    assert_eq!(
        (slime["hp"].clone(), slime["formation"].clone()),
        (json!(11), json!(3))
    );
    let with_read_only = file_mod(
        "a",
        &[],
        vec![(
            "monsters",
            json!({"monsters": {"$replace": base_doc["monsters"].clone()}}),
        )],
    );
    assert_eq!(
        kind_of(run(&spec, &pack, &[with_read_only])),
        PatchErrorKind::ReadOnlyField("formation".into())
    );
}

#[test]
fn lists_cannot_hold_unwritable_fields() {
    let item = strukt(vec![("x", FieldDef::opt(int(0, 9)).read_only())]);
    let doc = DocSpec {
        root: strukt(vec![(
            "l",
            FieldDef::req(Ty::List {
                item: Box::new(item),
                max_items: 4,
            }),
        )]),
        floats: lenient(),
        layout: Layout::File,
        extras: Extras::Refuse,
    };
    let spec = PackSpec {
        docs: BTreeMap::from([("d".to_owned(), doc)]),
        budgets: Vec::new(),
    };
    assert_eq!(
        validate_spec(&spec).unwrap_err().problem,
        SpecProblem::UnwritableInList
    );
}

#[test]
fn nullable_values_cannot_hold_unwritable_fields() {
    let inner = strukt(vec![
        ("x", FieldDef::opt(int(0, 9))),
        ("locked", FieldDef::opt(int(0, 9)).read_only()),
    ]);
    let doc = |field: Ty| DocSpec {
        root: strukt(vec![("n", FieldDef::opt(field))]),
        floats: lenient(),
        layout: Layout::File,
        extras: Extras::Refuse,
    };
    let spec = |field: Ty| PackSpec {
        docs: BTreeMap::from([("d".to_owned(), doc(field))]),
        budgets: Vec::new(),
    };
    let nested = strukt(vec![("deep", FieldDef::opt(inner.clone()))]);
    for refused in [inner, nested] {
        let err = validate_spec(&spec(Ty::Nullable(Box::new(refused)))).unwrap_err();
        assert_eq!(err.problem, SpecProblem::UnwritableInNullable, "{err:?}");
    }
    let writable = strukt(vec![("x", FieldDef::opt(int(0, 9)))]);
    validate_spec(&spec(Ty::Nullable(Box::new(writable)))).expect("all writable");
    validate_spec(&spec(Ty::Nullable(Box::new(int(0, 9))))).expect("a primitive");
}

#[test]
fn optional_values_cannot_need_fields_no_patch_may_write_back() {
    let doc = |field: Ty| DocSpec {
        root: strukt(vec![("o", FieldDef::opt(field))]),
        floats: lenient(),
        layout: Layout::File,
        extras: Extras::Refuse,
    };
    let spec = |field: Ty| PackSpec {
        docs: BTreeMap::from([("d".to_owned(), doc(field))]),
        budgets: Vec::new(),
    };
    let locked = |f: FieldDef| strukt(vec![("x", FieldDef::opt(int(0, 9))), ("locked", f)]);
    let required = FieldDef::req(int(0, 9));
    let refused = [
        locked(required.clone().read_only()),
        locked(required.clone().gated("edit")),
        strukt(vec![(
            "deep",
            FieldDef::req(locked(required.clone().read_only())),
        )]),
    ];
    for field in refused {
        let err = validate_spec(&spec(field)).unwrap_err();
        assert_eq!(err.problem, SpecProblem::UnwritableInOptional, "{err:?}");
        assert_eq!(err.at, ["d", "o"]);
    }
    let accepted = [
        // A default fills it in on `$replace`.
        locked(required.clone().read_only().with_default(json!(3))),
        // An optional read-only field may stay absent.
        locked(FieldDef::opt(int(0, 9)).read_only()),
        // An optional parent may stay absent too.
        strukt(vec![(
            "deep",
            FieldDef::opt(locked(FieldDef::opt(int(0, 9)))),
        )]),
    ];
    for field in accepted {
        validate_spec(&spec(field.clone())).unwrap_or_else(|e| panic!("{field:?}: {e:?}"));
    }
}

#[test]
fn an_optional_value_with_a_defaulted_read_only_field_is_written_back() {
    let inner = strukt(vec![
        ("x", FieldDef::opt(int(0, 9))),
        (
            "locked",
            FieldDef::req(int(0, 9)).read_only().with_default(json!(3)),
        ),
    ]);
    let doc = DocSpec {
        root: strukt(vec![("o", FieldDef::opt(inner))]),
        floats: lenient(),
        layout: Layout::File,
        extras: Extras::Refuse,
    };
    let spec = PackSpec {
        docs: BTreeMap::from([("d".to_owned(), doc)]),
        budgets: Vec::new(),
    };
    validate_spec(&spec).expect("valid");
    let base = decode_pack(
        &spec,
        &BTreeMap::from([(
            "d".to_owned(),
            DocWire::File(json!({"o": {"x": 1, "locked": 5}})),
        )]),
    )
    .expect("base");
    let unset = ModInput {
        id: "a".into(),
        depends: vec![],
        requires: vec![],
        patches: BTreeMap::from([("d".into(), DocWire::File(json!({"o": {"$unset": true}})))]),
    };
    let back = ModInput {
        id: "b".into(),
        depends: vec!["a".into()],
        requires: vec![],
        patches: BTreeMap::from([(
            "d".into(),
            DocWire::File(json!({"o": {"$replace": {"x": 2}}})),
        )]),
    };
    let composed = run(&spec, &base, &[unset, back]).expect("written back");
    assert_eq!(
        doc_value(&spec, &composed, "d"),
        json!({"o": {"x": 2, "locked": 3}})
    );
}
