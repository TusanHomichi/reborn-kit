//! Declared defaults: complete values written by a patch (`$add` rows,
//! `$replace` payloads) may omit a defaulted field, base data may not, the
//! schema says the same, and the spec rejects a default its own field
//! would not decode.

mod common;

use common::*;
use kit_pack::compose::{DocWire, decode_doc, diff_doc, doc_patch_to_wire, parse_doc_patch};
use kit_pack::error::PatchErrorKind;
use kit_pack::key::KeyTy;
use kit_pack::num::FloatPolicy;
use kit_pack::schema::{patch_schema, value_schema};
use kit_pack::ty::{
    DocSpec, Encoding, Extras, FieldDef, Layout, Order, PackSpec, Rows, SpecProblem, TableSpec, Ty,
    validate_spec,
};
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};

fn shop(price: FieldDef, floats: FloatPolicy) -> PackSpec {
    let table = TableSpec {
        name: Some("shop".into()),
        key: KeyTy::int(3),
        encoding: Encoding::KeyedArray {
            key_fields: vec!["id".into()],
            order: Order::Stable,
        },
        rows: Rows::Uniform(strukt(vec![
            ("name", FieldDef::req(s(8))),
            ("price", price),
            (
                "slot",
                FieldDef::req(int(0, 9)).read_only().with_default(json!(4)),
            ),
        ])),
        add: true,
        delete: true,
        min_rows: 0,
        max_rows: None,
    };
    PackSpec {
        docs: BTreeMap::from([(
            "shop".to_owned(),
            DocSpec {
                root: Ty::Table(Box::new(table)),
                floats,
                layout: Layout::File,
                extras: Extras::Refuse,
            },
        )]),
        budgets: Vec::new(),
    }
}

fn spec() -> PackSpec {
    let spec = shop(
        FieldDef::req(int(0, 999)).with_default(json!(0)),
        FloatPolicy::Disallow,
    );
    validate_spec(&spec).expect("valid spec");
    spec
}

fn base() -> Value {
    json!([{"id": 1, "name": "Herb", "price": 10, "slot": 2}])
}

#[test]
fn an_added_row_takes_the_declared_defaults() {
    let spec = spec();
    let pack = pack_of(&spec, vec![("shop", base())]);
    let add = json!({"$add": {"5": {"name": "Rope"}}});
    let out = run(&spec, &pack, &[file_mod("a", &[], vec![("shop", add)])]).unwrap();
    assert_eq!(
        doc_value(&spec, &out, "shop"),
        json!([
            {"id": 1, "name": "Herb", "price": 10, "slot": 2},
            {"id": 5, "name": "Rope", "price": 0, "slot": 4}
        ])
    );
}

#[test]
fn a_replace_payload_takes_the_declared_defaults() {
    let spec = spec();
    let pack = pack_of(&spec, vec![("shop", base())]);
    let replace = json!({"$replace": [{"id": 1, "name": "Herb"}, {"id": 2, "name": "Rope"}]});
    let out = run(&spec, &pack, &[file_mod("a", &[], vec![("shop", replace)])]).unwrap();
    // Record 1 keeps its read-only slot; record 2 is new and takes the default.
    assert_eq!(
        doc_value(&spec, &out, "shop"),
        json!([
            {"id": 1, "name": "Herb", "price": 0, "slot": 2},
            {"id": 2, "name": "Rope", "price": 0, "slot": 4}
        ])
    );
}

#[test]
fn base_data_must_spell_every_required_field() {
    let spec = spec();
    let doc = &spec.docs["shop"];
    let err = decode_doc(
        doc,
        &DocWire::File(json!([{"id": 1, "name": "Herb", "slot": 2}])),
    )
    .unwrap_err();
    assert_eq!(err.kind, PatchErrorKind::MissingField("price".into()));
}

#[test]
fn a_patch_may_not_write_a_read_only_default() {
    let spec = spec();
    let doc = &spec.docs["shop"];
    let add = json!({"$add": {"5": {"name": "Rope", "slot": 4}}});
    let err = parse_doc_patch(doc, &DocWire::File(add), &BTreeSet::new()).unwrap_err();
    assert_eq!(err.kind, PatchErrorKind::ReadOnlyField("slot".into()));
}

#[test]
fn the_schema_agrees_with_the_runtime_about_defaults() {
    let spec = spec();
    let doc = &spec.docs["shop"];
    let none = BTreeSet::new();
    let patch = jsonschema::draft202012::new(&patch_schema(doc, &none)).expect("compiles");
    let value = jsonschema::draft202012::new(&value_schema(doc)).expect("compiles");
    let short = json!({"$add": {"5": {"name": "Rope"}}});
    assert!(patch.is_valid(&short));
    assert!(parse_doc_patch(doc, &DocWire::File(short), &none).is_ok());
    let unnamed = json!({"$add": {"5": {"price": 1}}});
    assert!(!patch.is_valid(&unnamed));
    assert!(parse_doc_patch(doc, &DocWire::File(unnamed), &none).is_err());
    assert!(!value.is_valid(&json!([{"id": 1, "name": "Herb", "slot": 2}])));
    let text = patch_schema(doc, &none).to_string();
    assert!(text.contains(r#""default":0"#), "default annotated: {text}");
}

#[test]
fn a_diff_of_a_defaulted_add_round_trips() {
    let spec = spec();
    let doc = &spec.docs["shop"];
    let none = BTreeSet::new();
    let pack = pack_of(&spec, vec![("shop", base())]);
    let add = json!({"$add": {"5": {"name": "Rope"}}});
    let out = run(&spec, &pack, &[file_mod("a", &[], vec![("shop", add)])]).unwrap();
    let p = diff_doc(doc, &pack.docs["shop"], &out.pack.docs["shop"], &none)
        .unwrap()
        .expect("a change");
    let DocWire::File(wire) = doc_patch_to_wire(doc, &p) else {
        panic!("file doc")
    };
    let again = run(&spec, &pack, &[file_mod("b", &[], vec![("shop", wire)])]).unwrap();
    assert_eq!(
        doc_value(&spec, &again, "shop"),
        doc_value(&spec, &out, "shop")
    );
}

#[test]
fn the_spec_rejects_a_default_its_field_would_not_decode() {
    for (default, floats) in [
        (json!(1000), FloatPolicy::Disallow),
        (json!("0"), FloatPolicy::Disallow),
        (json!(1.0), FloatPolicy::Disallow),
        (json!(1.0), lenient()),
    ] {
        let spec = shop(
            FieldDef::req(int(0, 999)).with_default(default.clone()),
            floats,
        );
        let err = validate_spec(&spec).unwrap_err();
        assert_eq!(err.problem, SpecProblem::BadDefault, "{default} {floats:?}");
    }
}
