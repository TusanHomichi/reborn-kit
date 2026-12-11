//! Root extras ([`Extras::KeepFromRoot`]): undeclared members of root
//! documents survive a decode/encode round trip and ride along with their
//! struct, while every patch (sparse edits, `$add`, `$replace`, union
//! switches) and every patch schema still refuses them.

mod support;

use kit_diag::SourceMap;
use kit_pack::apply::{ApplyCx, History};
use kit_pack::codec::{CodecCx, CodecError, ShorthandCodec};
use kit_pack::compose::{
    DocPatch, DocWire, apply_doc, decode_doc, diff_doc, doc_patch_to_wire, encode_doc,
    parse_doc_patch,
};
use kit_pack::content::{ContentSpec, Site};
use kit_pack::error::{PatchErrorKind, SegRef};
use kit_pack::key::KeyTy;
use kit_pack::loader::{LoadOptions, load};
use kit_pack::node::Node;
use kit_pack::num::FloatPolicy;
use kit_pack::provenance::Off;
use kit_pack::report::KitPackErrorKind;
use kit_pack::schema::{patch_schema, value_schema};
use kit_pack::source::MemorySource;
use kit_pack::ty::{
    DocSpec, Encoding, Extras, FieldDef, Layout, Order, Rows, StructTy, TableSpec, Ty, UnionTy,
};
use serde_json::{Map, Value, json};
use std::collections::{BTreeMap, BTreeSet};
use support::{manifest, open, overlay};

fn str_ty() -> Ty {
    Ty::Str {
        max_chars: 16,
        charset: None,
    }
}

/// A book: a title, a cover, and pages (an id-keyed table) whose art is a
/// tagged union.
fn book(extras: Extras) -> DocSpec {
    let art = Ty::Union(UnionTy {
        kind_field: "kind".into(),
        variants: BTreeMap::from([
            (
                "pic".into(),
                StructTy::of(vec![("n", FieldDef::req(Ty::Int { min: 0, max: 99 }))]),
            ),
            ("none".into(), StructTy::default()),
        ]),
    });
    let pages = Ty::Table(Box::new(TableSpec {
        name: Some("pages".into()),
        key: KeyTy::int(2),
        encoding: Encoding::KeyedArray {
            key_fields: vec!["id".into()],
            order: Order::Stable,
        },
        rows: Rows::Uniform(Ty::Struct(StructTy::of(vec![
            ("text", FieldDef::req(str_ty())),
            ("art", FieldDef::opt(art)),
        ]))),
        add: true,
        delete: true,
        min_rows: 0,
        max_rows: None,
    }));
    let cover = Ty::Struct(StructTy::of(vec![(
        "color",
        FieldDef::req(Ty::Int { min: 0, max: 9 }),
    )]));
    DocSpec {
        root: Ty::Struct(StructTy::of(vec![
            ("title", FieldDef::req(str_ty())),
            ("cover", FieldDef::req(cover)),
            ("pages", FieldDef::req(pages)),
        ])),
        floats: FloatPolicy::Disallow,
        layout: Layout::File,
        extras: Extras::Refuse,
    }
    .with_extras(extras)
}

/// Base data with builder metadata at every level.
fn root_value() -> Value {
    json!({
        "title": "Tales",
        "_builder": {"tool": "packer", "v": 3, "inputs": ["a", "b"]},
        "_crc": 123,
        "cover": {"color": 2, "_note": "matte"},
        "pages": [
            {"id": 1, "text": "Once", "_src": "p1.txt",
             "art": {"kind": "pic", "n": 4, "_hint": "left"}},
            {"id": 2, "text": "Then", "_src": "p2.txt", "art": {"kind": "none", "_hint": 0}}
        ]
    })
}

fn decoded(doc: &DocSpec, v: &Value) -> Result<Node, PatchErrorKind> {
    decode_doc(doc, &DocWire::File(v.clone())).map_err(|e| e.kind)
}

fn file(doc: &DocSpec, node: &Node) -> Value {
    match encode_doc(doc, node) {
        DocWire::File(v) => v,
        DocWire::Dir(_) => panic!("one file"),
    }
}

fn apply(doc: &DocSpec, base: &Node, patch: &DocPatch) -> Result<Node, PatchErrorKind> {
    let caps = BTreeSet::new();
    let mut node = base.clone();
    let mut history = History::default();
    let mut conflicts = Vec::new();
    let mut cx = ApplyCx {
        mod_ix: 0,
        caps: &caps,
        home: None,
        history: &mut history,
        rec: &mut Off,
        conflicts: &mut conflicts,
        path: vec![SegRef::Doc("book")],
    };
    apply_doc(doc, &mut node, patch, &mut cx).map_err(|e| e.kind)?;
    Ok(node)
}

fn patched(doc: &DocSpec, base: &Node, body: Value) -> Result<Node, PatchErrorKind> {
    let patch = parse_doc_patch(doc, &DocWire::File(body), &BTreeSet::new()).map_err(|e| e.kind)?;
    apply(doc, base, &patch)
}

#[test]
fn a_root_document_keeps_its_extras_through_a_round_trip() {
    let doc = book(Extras::KeepFromRoot);
    let node = decoded(&doc, &root_value()).expect("decodes");
    assert_eq!(file(&doc, &node), root_value());
    let refusing = book(Extras::Refuse);
    assert_eq!(
        decoded(&refusing, &root_value()),
        Err(PatchErrorKind::UnknownField("_builder".into()))
    );
}

#[test]
fn kept_extras_follow_the_number_policy_and_never_spell_a_directive() {
    let doc = book(Extras::KeepFromRoot);
    let with = |key: &str, value: Value| {
        let mut v = root_value();
        v[key] = value;
        decoded(&doc, &v)
    };
    assert_eq!(
        with("_ratio", json!(1.5)),
        Err(PatchErrorKind::NotAnInteger)
    );
    assert_eq!(
        with("_ratio", json!(2.0)),
        Err(PatchErrorKind::IntegralFloat)
    );
    assert_eq!(
        with("$meta", json!(1)),
        Err(PatchErrorKind::ReservedKey("$meta".into()))
    );
    assert_eq!(
        with("_meta", json!({"$inner": 1})),
        Err(PatchErrorKind::ReservedKey("$inner".into()))
    );
    assert!(with("_meta", json!({"deep": [1, {"x": null}]})).is_ok());
}

#[test]
fn every_patch_refuses_undeclared_fields_even_ones_the_root_has() {
    let doc = book(Extras::KeepFromRoot);
    let base = decoded(&doc, &root_value()).expect("decodes");
    for body in [
        json!({"_crc": 123}),
        json!({"_new": 1}),
        json!({"cover": {"_note": "matte"}}),
        json!({"cover": {"$replace": {"color": 1, "_note": "matte"}}}),
        json!({"pages": {"1": {"_src": "p1.txt"}}}),
        json!({"pages": {"$add": {"9": {"text": "x", "_src": "y"}}}}),
        json!({"pages": {"$replace": [{"id": 1, "text": "x", "_src": "p1.txt"}]}}),
        json!({"pages": {"1": {"art": {"kind": "none", "_hint": 0}}}}),
        json!({"pages": {"1": {"art": {"_hint": "left"}}}}),
    ] {
        let result = patched(&doc, &base, body.clone());
        assert!(
            matches!(result, Err(PatchErrorKind::UnknownField(ref f)) if f.starts_with('_')),
            "{body}: {result:?}"
        );
    }
}

#[test]
fn a_whole_replacement_keeps_extras_and_a_variant_switch_drops_them() {
    let doc = book(Extras::KeepFromRoot);
    let base = decoded(&doc, &root_value()).expect("decodes");
    let cover =
        patched(&doc, &base, json!({"cover": {"$replace": {"color": 9}}})).expect("applies");
    assert_eq!(
        file(&doc, &cover)["cover"],
        json!({"color": 9, "_note": "matte"})
    );
    let reordered = patched(
        &doc,
        &base,
        json!({"pages": {"$replace": [
            {"id": 2, "text": "Then"},
            {"id": 1, "text": "Once!", "art": {"kind": "pic", "n": 4}}
        ]}}),
    )
    .expect("applies");
    assert_eq!(
        file(&doc, &reordered)["pages"],
        json!([
            {"id": 2, "text": "Then", "_src": "p2.txt"},
            {"id": 1, "text": "Once!", "_src": "p1.txt",
             "art": {"kind": "pic", "n": 4, "_hint": "left"}}
        ])
    );
    let whole = patched(
        &doc,
        &base,
        json!({"$replace": {"title": "New", "cover": {"color": 1}, "pages": []}}),
    )
    .expect("applies");
    let whole = file(&doc, &whole);
    assert_eq!(whole["_builder"], root_value()["_builder"]);
    assert_eq!(whole["cover"]["_note"], json!("matte"));
    let same = patched(
        &doc,
        &base,
        json!({"pages": {"1": {"art": {"$replace": {"kind": "pic", "n": 7}}}}}),
    )
    .expect("applies");
    assert_eq!(
        file(&doc, &same)["pages"][0]["art"],
        json!({"kind": "pic", "n": 7, "_hint": "left"})
    );
    let switched = patched(
        &doc,
        &base,
        json!({"pages": {"1": {"art": {"kind": "none"}}}}),
    )
    .expect("applies");
    assert_eq!(
        file(&doc, &switched)["pages"][0]["art"],
        json!({"kind": "none"})
    );
}

/// `apply(base, diff(base, x)) == x` through the patch's wire form.
fn law(doc: &DocSpec, base: &Node, x: &Node) -> Result<(), PatchErrorKind> {
    let caps = BTreeSet::new();
    let Some(patch) = diff_doc(doc, base, x, &caps).map_err(|e| e.kind)? else {
        assert_eq!(base, x);
        return Ok(());
    };
    let wire = doc_patch_to_wire(doc, &patch);
    let reparsed = parse_doc_patch(doc, &wire, &caps).expect("the diff reparses");
    let applied = apply(doc, base, &reparsed).expect("the diff applies");
    assert_eq!(file(doc, &applied), file(doc, x), "{wire:?}");
    Ok(())
}

#[test]
fn diff_and_apply_agree_on_documents_with_extras() {
    let doc = book(Extras::KeepFromRoot);
    let base = decoded(&doc, &root_value()).expect("decodes");
    for body in [
        json!({"title": "Other"}),
        json!({"cover": {"color": 7}}),
        json!({"cover": {"$replace": {"color": 9}}}),
        json!({"pages": {"1": {"text": "x"}, "$delete": [2], "$add": {"5": {"text": "new"}}}}),
        json!({"pages": {"$replace": [{"id": 2, "text": "Then"}, {"id": 1, "text": "Once"}]}}),
        json!({"pages": {"1": {"art": {"kind": "none"}}}}),
        json!({"pages": {"1": {"art": {"n": 9}}, "2": {"art": {"$unset": true}}}}),
    ] {
        let x = patched(&doc, &base, body.clone()).expect("applies");
        law(&doc, &base, &x).unwrap_or_else(|e| panic!("{body}: {e:?}"));
    }
    // An edit no patch can make: a kept field changed, dropped or added.
    for (pointer, value) in [
        ("/_crc", Some(json!(124))),
        ("/cover/_note", None),
        ("/pages/0/_new", Some(json!(1))),
        ("/pages/1/art/_hint", Some(json!(1))),
    ] {
        let mut edited = root_value();
        let (parent, last) = pointer.rsplit_once('/').expect("pointer");
        let target = edited.pointer_mut(parent).and_then(Value::as_object_mut);
        let target: &mut Map<String, Value> = target.expect("parent");
        match value {
            Some(v) => {
                target.insert(last.to_owned(), v);
            }
            None => {
                target.remove(last);
            }
        }
        let x = decoded(&doc, &edited).expect("decodes");
        let result = law(&doc, &base, &x);
        assert!(
            matches!(
                result,
                Err(PatchErrorKind::UnknownField(_) | PatchErrorKind::UnwritableChanged(_))
            ),
            "{pointer}: {result:?}"
        );
    }
}

#[test]
fn only_the_base_value_schema_admits_extras() {
    let doc = book(Extras::KeepFromRoot);
    let value = jsonschema::draft202012::new(&value_schema(&doc)).expect("compiles");
    let patch =
        jsonschema::draft202012::new(&patch_schema(&doc, &BTreeSet::new())).expect("compiles");
    let strict =
        jsonschema::draft202012::new(&value_schema(&book(Extras::Refuse))).expect("compiles");
    assert!(value.is_valid(&root_value()));
    assert!(!strict.is_valid(&root_value()));
    let mut cases = vec![(root_value(), true)];
    for (key, extra) in [
        ("$meta", json!(1)),
        ("_meta", json!({"$inner": 1})),
        ("_ratio", json!(1.5)),
        ("_ok", json!([1, "two", null, {"x": true}])),
    ] {
        let mut v = root_value();
        v[key] = extra;
        cases.push((v, key == "_ok"));
    }
    for (v, ok) in cases {
        assert_eq!(decoded(&doc, &v).is_ok(), ok, "decoder on {v}");
        assert_eq!(value.is_valid(&v), ok, "value schema on {v}");
    }
    for body in [
        json!({"_crc": 1}),
        json!({"cover": {"_note": "x"}}),
        json!({"cover": {"$replace": {"color": 1, "_note": "x"}}}),
        json!({"pages": {"$add": {"9": {"text": "x", "_src": "y"}}}}),
    ] {
        assert!(!patch.is_valid(&body), "{body}");
    }
    assert!(patch.is_valid(&json!({"cover": {"color": 1}})));
}

/// `retitle: s` writes a page's `text`; `!drop` and `!mutate` also touch
/// the page's kept `_src`, which no codec may.
struct Retitle;

impl ShorthandCodec for Retitle {
    fn name(&self) -> &'static str {
        "retitle"
    }
    fn keys(&self) -> &'static [&'static str] {
        &["retitle"]
    }
    fn writes(&self) -> &'static [&'static str] {
        &["text"]
    }
    fn expand(
        &self,
        _: &CodecCx<'_>,
        base: &Value,
        shorthand: &Map<String, Value>,
    ) -> Result<Value, CodecError> {
        let text = shorthand["retitle"].as_str().ok_or("a string")?;
        let mut out = base.clone();
        out["text"] = json!(text);
        let row = out.as_object_mut().ok_or("a row")?;
        match text {
            "!drop" => {
                row.remove("_src");
            }
            "!mutate" => {
                row.insert("_src".into(), json!("elsewhere"));
            }
            _ => {}
        }
        Ok(out)
    }
    fn encode(&self, _: &CodecCx<'_>, _: &Value, _: &Value) -> Option<Map<String, Value>> {
        None
    }
}

fn content_spec() -> ContentSpec {
    let pack = kit_pack::ty::PackSpec {
        docs: BTreeMap::from([("book".into(), book(Extras::KeepFromRoot))]),
        budgets: Vec::new(),
    };
    ContentSpec::builder(pack)
        .file("book", "data/book.json")
        .codec(Site::Rows("pages".into()), Retitle)
        .build()
        .expect("spec")
}

fn root() -> MemorySource {
    MemorySource::new("root")
        .with("mod.json", manifest("base", "base", json!({})))
        .with("data/book.json", root_value().to_string())
}

fn load_with(body: &str) -> Result<Value, kit_pack::report::Report> {
    let mut sources = SourceMap::new();
    let root = open(root(), &mut sources);
    let edit = open(
        overlay("edit", json!({}), &[("patches/data/book.json", body)]),
        &mut sources,
    );
    let content = load(
        &content_spec(),
        &[&root, &edit],
        &LoadOptions::default(),
        &mut sources,
    )?;
    match content.value("book") {
        Some(DocWire::File(v)) => Ok(v),
        other => panic!("one file: {other:?}"),
    }
}

#[test]
fn loaded_documents_keep_extras_and_codecs_may_not_touch_them() {
    let book = load_with(r#"{"cover": {"color": 5}, "pages": {"2": {"retitle": "Later"}}}"#)
        .expect("loads");
    let mut want = root_value();
    want["cover"]["color"] = json!(5);
    want["pages"][1]["text"] = json!("Later");
    assert_eq!(book, want);
    for text in ["!drop", "!mutate"] {
        let body = json!({"pages": {"1": {"retitle": text}}}).to_string();
        let report = load_with(&body).expect_err(text);
        let [error] = report.errors.as_slice() else {
            panic!("one error: {report}")
        };
        assert!(
            matches!(
                &*error.kind,
                KitPackErrorKind::ShorthandOutsideWrites { codec: "retitle", field } if field == "_src"
            ),
            "{text}: {error:?}"
        );
        assert_eq!(error.pointer(), "/pages/1/retitle");
    }
    let report = load_with(r#"{"pages": {"1": {"_src": "p1.txt"}}}"#).expect_err("refused");
    assert!(matches!(
        &*report.errors[0].kind,
        KitPackErrorKind::Patch(PatchErrorKind::UnknownField(f)) if f == "_src"
    ));
}

#[test]
fn a_merged_directory_keeps_extras_in_every_file() {
    let scenes = DocSpec {
        root: Ty::Table(Box::new(TableSpec {
            name: None,
            key: KeyTy::str(8),
            encoding: Encoding::MapObject,
            rows: Rows::Uniform(Ty::Struct(StructTy::of(vec![(
                "text",
                FieldDef::req(str_ty()),
            )]))),
            add: true,
            delete: true,
            min_rows: 0,
            max_rows: None,
        })),
        floats: FloatPolicy::Disallow,
        layout: Layout::Dir,
        extras: Extras::Refuse,
    }
    .with_extras(Extras::KeepFromRoot);
    let wire = DocWire::Dir(BTreeMap::from([
        (
            "a.json".to_owned(),
            json!({"x": {"text": "hi", "_line": 3}}),
        ),
        ("b.json".to_owned(), json!({"y": {"text": "yo"}})),
    ]));
    let node = decode_doc(&scenes, &wire).expect("decodes");
    assert_eq!(encode_doc(&scenes, &node), wire);
}

fn list_doc(extras: Extras) -> DocSpec {
    let item = Ty::Struct(StructTy::of(vec![(
        "a",
        FieldDef::req(Ty::Int { min: 0, max: 99 }),
    )]));
    let list_ty = Ty::List {
        item: Box::new(item),
        max_items: 8,
    };
    let nested_list = Ty::List {
        item: Box::new(list_ty.clone()),
        max_items: 4,
    };
    let rows = Ty::Table(Box::new(TableSpec {
        name: Some("rows".into()),
        key: KeyTy::int(2),
        encoding: Encoding::KeyedArray {
            key_fields: vec!["id".into()],
            order: Order::Stable,
        },
        rows: Rows::Uniform(Ty::Struct(StructTy::of(vec![(
            "items",
            FieldDef::req(list_ty.clone()),
        )]))),
        add: true,
        delete: true,
        min_rows: 0,
        max_rows: None,
    }));
    DocSpec {
        root: Ty::Struct(StructTy::of(vec![
            ("title", FieldDef::req(str_ty())),
            ("items", FieldDef::req(list_ty.clone())),
            (
                "extra_items",
                FieldDef::opt(Ty::Nullable(Box::new(list_ty))),
            ),
            ("nested", FieldDef::opt(nested_list)),
            ("rows", FieldDef::req(rows)),
        ])),
        floats: FloatPolicy::Disallow,
        layout: Layout::File,
        extras: Extras::Refuse,
    }
    .with_extras(extras)
}

fn list_root_value() -> Value {
    json!({
        "title": "t",
        "items": [{"a": 1, "_x": "keep"}, {"a": 2}],
        "extra_items": null,
        "nested": [[{"a": 3, "_n": "nest"}]],
        "rows": [
            {"id": 1, "_row": "r1", "items": [{"a": 10, "_x": "in_row"}]},
            {"id": 2, "items": [{"a": 20}]}
        ]
    })
}

#[test]
fn lists_of_structs_keep_extras_until_replaced_and_preserve_diff_law() {
    let doc = list_doc(Extras::KeepFromRoot);
    let base_wire = list_root_value();
    let base = decoded(&doc, &base_wire).expect("decodes");
    assert_eq!(file(&doc, &base), base_wire);

    let value = jsonschema::draft202012::new(&value_schema(&doc)).expect("compiles");
    let patch =
        jsonschema::draft202012::new(&patch_schema(&doc, &BTreeSet::new())).expect("compiles");
    assert!(value.is_valid(&base_wire));

    // A sparse edit elsewhere keeps every list extra; replacing a list drops them.
    for body in [
        json!({"title": "t2"}),
        json!({"items": [{"a": 7}, {"a": 2}]}),
        json!({"extra_items": [{"a": 1}]}),
        json!({"nested": [[{"a": 4}]]}),
    ] {
        assert!(patch.is_valid(&body), "{body}");
        let x = patched(&doc, &base, body.clone()).expect("applies");
        law(&doc, &base, &x).unwrap_or_else(|e| panic!("{body}: {e:?}"));
    }

    let kept_title = patched(&doc, &base, json!({"title": "t2"})).expect("applies");
    assert_eq!(file(&doc, &kept_title)["items"], base_wire["items"]);
    let replaced_items =
        patched(&doc, &base, json!({"items": [{"a": 7}, {"a": 2}]})).expect("applies");
    assert_eq!(
        file(&doc, &replaced_items)["items"],
        json!([{"a": 7}, {"a": 2}])
    );

    // Every patch form refuses extras inside a replaced list.
    for bad in [
        json!({"items": [{"a": 7, "_x": "keep"}, {"a": 2}]}),
        json!({"extra_items": [{"a": 1, "_x": "keep"}]}),
        json!({"nested": [[{"a": 4, "_n": "nest"}]]}),
    ] {
        assert!(!patch.is_valid(&bad), "{bad}");
        let res = patched(&doc, &base, bad.clone());
        assert!(
            matches!(res, Err(PatchErrorKind::UnknownField(_))),
            "{bad}: {res:?}"
        );
    }

    // `diff` refuses any change whose replaced list still carries extras,
    // rather than emitting an unparseable patch.
    for edit in [
        |v: &mut Value| v["items"][0]["a"] = json!(5),
        |v: &mut Value| v["extra_items"] = json!([{"a": 1, "_x": "keep"}]),
        |v: &mut Value| v["nested"][0][0]["a"] = json!(9),
        |v: &mut Value| {
            let arr = v["rows"].as_array().expect("rows");
            v["rows"] = json!([arr[1].clone(), arr[0].clone()]);
        },
    ] {
        let mut v = base_wire.clone();
        edit(&mut v);
        let x = decoded(&doc, &v).expect("decodes");
        let err = law(&doc, &base, &x).expect_err("cannot emit extras inside Set/$replace");
        assert_eq!(err, PatchErrorKind::UnwritableChanged("$replace".into()));
    }

    // Reordering a stable table while dropping the list's item extra still
    // keeps the row's own `_row` extra and satisfies the diff/apply law.
    let mut reordered = base_wire.clone();
    let arr = reordered["rows"].as_array().expect("rows");
    let mut first_row = arr[0].clone();
    first_row["items"] = json!([{"a": 10}]);
    reordered["rows"] = json!([arr[1].clone(), first_row]);
    let x = decoded(&doc, &reordered).expect("decodes");
    law(&doc, &base, &x).expect("diff/apply succeeds once list extras drop");
}

struct ReListTitle;

impl ShorthandCodec for ReListTitle {
    fn name(&self) -> &'static str {
        "relist_title"
    }
    fn keys(&self) -> &'static [&'static str] {
        &["retitle"]
    }
    fn writes(&self) -> &'static [&'static str] {
        &["title"]
    }
    fn expand(
        &self,
        _: &CodecCx<'_>,
        base: &Value,
        shorthand: &Map<String, Value>,
    ) -> Result<Value, CodecError> {
        let text = shorthand["retitle"].as_str().ok_or("a string")?;
        let mut out = base.clone();
        out["title"] = json!(text);
        match text {
            "!drop" => {
                out["items"][0].as_object_mut().expect("item").remove("_x");
            }
            "!mutate" => {
                out["items"][0]["_x"] = json!("other");
            }
            _ => {}
        }
        Ok(out)
    }
    fn encode(&self, _: &CodecCx<'_>, _: &Value, _: &Value) -> Option<Map<String, Value>> {
        None
    }
}

struct SetItems;

impl ShorthandCodec for SetItems {
    fn name(&self) -> &'static str {
        "set_items"
    }
    fn keys(&self) -> &'static [&'static str] {
        &["set_items"]
    }
    fn writes(&self) -> &'static [&'static str] {
        &["items"]
    }
    fn expand(
        &self,
        _: &CodecCx<'_>,
        base: &Value,
        shorthand: &Map<String, Value>,
    ) -> Result<Value, CodecError> {
        let mode = shorthand["set_items"].as_str().ok_or("a string")?;
        let mut out = base.clone();
        match mode {
            "clean" => {
                out["items"] = json!([{"a": 5}, {"a": 2}]);
            }
            "keep_extra" => {
                out["items"] = json!([{"a": 5, "_x": "keep"}, {"a": 2}]);
            }
            "add_extra" => {
                out["items"] = json!([{"a": 1, "_x": "keep"}, {"a": 2}, {"a": 9, "_x": "new"}]);
            }
            _ => {}
        }
        Ok(out)
    }
    fn encode(&self, _: &CodecCx<'_>, _: &Value, _: &Value) -> Option<Map<String, Value>> {
        None
    }
}

fn load_list_codec(
    body: &str,
) -> Result<(Value, SourceMap), (kit_pack::report::Report, SourceMap)> {
    let item = Ty::Struct(StructTy::of(vec![(
        "a",
        FieldDef::req(Ty::Int { min: 0, max: 99 }),
    )]));
    let doc = DocSpec {
        root: Ty::Struct(StructTy::of(vec![
            ("title", FieldDef::req(str_ty())),
            (
                "items",
                FieldDef::req(Ty::List {
                    item: Box::new(item),
                    max_items: 8,
                }),
            ),
        ])),
        floats: FloatPolicy::Disallow,
        layout: Layout::File,
        extras: Extras::Refuse,
    }
    .with_extras(Extras::KeepFromRoot);
    let spec = ContentSpec::builder(kit_pack::ty::PackSpec {
        docs: BTreeMap::from([("list".into(), doc)]),
        budgets: Vec::new(),
    })
    .file("list", "data/list.json")
    .codec(Site::Root("list".into()), ReListTitle)
    .codec(Site::Root("list".into()), SetItems)
    .build()
    .expect("spec");

    let mut sources = SourceMap::new();
    let root = open(
        MemorySource::new("root")
            .with("mod.json", manifest("base", "base", json!({})))
            .with(
                "data/list.json",
                json!({"title": "t", "items": [{"a": 1, "_x": "keep"}, {"a": 2}]}).to_string(),
            ),
        &mut sources,
    );
    let edit = open(
        overlay("edit", json!({}), &[("patches/data/list.json", body)]),
        &mut sources,
    );
    match load(
        &spec,
        &[&root, &edit],
        &LoadOptions::default(),
        &mut sources,
    ) {
        Ok(content) => match content.value("list") {
            Some(DocWire::File(v)) => Ok((v, sources)),
            other => panic!("one file: {other:?}"),
        },
        Err(report) => Err((report, sources)),
    }
}

#[test]
fn codecs_on_documents_with_list_extras() {
    // Untouched list keeps item extras.
    let (ok, _) = load_list_codec(r#"{"retitle": "next"}"#).expect("loads");
    assert_eq!(
        ok,
        json!({"title": "next", "items": [{"a": 1, "_x": "keep"}, {"a": 2}]})
    );

    // Dropping or mutating an item's extra outside `writes()` fails as ShorthandOutsideWrites.
    for text in ["!drop", "!mutate"] {
        let body = json!({"retitle": text}).to_string();
        let (report, _) = load_list_codec(&body).expect_err(text);
        let [error] = report.errors.as_slice() else {
            panic!("one error: {report}")
        };
        assert!(
            matches!(
                &*error.kind,
                KitPackErrorKind::ShorthandOutsideWrites { codec: "relist_title", field }
                    if field == "items"
            ),
            "{text}: {error:?}"
        );
        assert_eq!(error.pointer(), "/retitle");
    }

    // A codec declaring `items` can replace the list cleanly (dropping old extras).
    let (clean, _) = load_list_codec(r#"{"set_items": "clean"}"#).expect("loads");
    assert_eq!(clean, json!({"title": "t", "items": [{"a": 5}, {"a": 2}]}));

    // A codec returning extras inside its replaced list is refused at its own shorthand key.
    for mode in ["keep_extra", "add_extra"] {
        let body = format!("{{\n  \"set_items\": \"{mode}\"\n}}");
        let (report, sources) = load_list_codec(&body).expect_err(mode);
        let [error] = report.errors.as_slice() else {
            panic!("one error: {report}")
        };
        assert!(
            matches!(
                &*error.kind,
                KitPackErrorKind::Patch(PatchErrorKind::UnwritableChanged(_))
            ),
            "{mode}: {error:?}"
        );
        assert_eq!(error.pointer(), "/set_items");
        let rendered = report.render(&sources);
        assert!(
            rendered.contains("edit/patches/data/list.json:2:16"),
            "{rendered}"
        );
    }
}
