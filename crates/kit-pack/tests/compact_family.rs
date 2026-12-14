//! Opt-in compact storage for eager file families (`ContentSpecBuilder::compact`)
//! and single-pass `load_checked`: preserves `Node::Any(Value)`, `Content::get`,
//! `doc`, `value`, `doc_names`, eager validation, fault locations, reload
//! diagnostics, prior bytes on silent source mutation, exact numeric/ordering
//! fidelity and provenance history without rereading mutable sources.

mod support;

use kit_diag::{DecodeErrorKind, SourceMap};
use kit_pack::compose::DocWire;
use kit_pack::constraints::Violation;
use kit_pack::content::{ContentSpec, ContentSpecError, Site};
use kit_pack::discovery::open_pack;
use kit_pack::error::{PatchErrorKind, Seg};
use kit_pack::key::{Key, KeyTy};
use kit_pack::loader::{Finding, LoadOptions, Reloaded, Rule, RuleCx, check, load, load_checked};
use kit_pack::node::Node;
use kit_pack::num::{FloatPolicy, FloatWidth};
use kit_pack::report::KitPackErrorKind;
use kit_pack::source::{MemorySource, PackSource, RelPath, SourceError, SourceErrorKind};
use kit_pack::ty::{
    DocSpec, Encoding, Extras, FieldDef, Layout, Order, PackSpec, Rows, StructTy, TableSpec, Ty,
    UnionTy,
};
use serde::Deserialize;
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::sync::{Arc, RwLock};
use support::*;

/// An in-memory `PackSource` whose files can be mutated or removed silently
/// after mount, while counting every `read` call per path.
#[derive(Debug)]
struct CountingMutableSource {
    label: String,
    files: RwLock<BTreeMap<RelPath, Vec<u8>>>,
    reads: RwLock<BTreeMap<String, usize>>,
}

impl CountingMutableSource {
    fn from_memory(src: &MemorySource) -> Self {
        let mut files = BTreeMap::new();
        for path in src.list().expect("list") {
            let bytes = src.read(&path).expect("read");
            files.insert(path, bytes);
        }
        Self {
            label: src.label().to_owned(),
            files: RwLock::new(files),
            reads: RwLock::new(BTreeMap::new()),
        }
    }

    fn set(&self, path: &str, bytes: impl Into<Vec<u8>>) {
        let rel = RelPath::parse(path).expect("valid path");
        self.files.write().expect("lock").insert(rel, bytes.into());
    }

    fn remove(&self, path: &str) {
        let rel = RelPath::parse(path).expect("valid path");
        self.files.write().expect("lock").remove(&rel);
    }

    fn read_count(&self, path: &str) -> usize {
        self.reads
            .read()
            .expect("lock")
            .get(path)
            .copied()
            .unwrap_or(0)
    }
}

impl PackSource for CountingMutableSource {
    fn label(&self) -> &str {
        &self.label
    }

    fn list(&self) -> Result<Vec<RelPath>, SourceError> {
        Ok(self.files.read().expect("lock").keys().cloned().collect())
    }

    fn read(&self, path: &RelPath) -> Result<Vec<u8>, SourceError> {
        *self
            .reads
            .write()
            .expect("lock")
            .entry(path.as_str().to_owned())
            .or_default() += 1;
        self.files
            .read()
            .expect("lock")
            .get(path)
            .cloned()
            .ok_or_else(|| SourceError {
                source_label: self.label.clone(),
                path: Some(path.to_string()),
                kind: SourceErrorKind::NotFound,
            })
    }
}

fn eager_maps_spec(compact: bool, open: bool) -> ContentSpec {
    let mut b = ContentSpec::builder(pack_spec())
        .file("items", "data/items.json")
        .merged_dir("dialogue", "data/dialogue", "json")
        .each_file("maps", "maps", "json")
        .codec(Site::Rows("dialogue".into()), Lines)
        .codec(Site::Root("maps".into()), Shift)
        .extra_dir("scripts");
    if open {
        b = b.open_family("maps");
    }
    if compact {
        b = b.compact("maps");
    }
    b.build().expect("valid spec")
}

fn parses(sources: &SourceMap, label: &str, path: &str) -> usize {
    sources
        .parse_counts()
        .get(&(label.to_owned(), path.to_owned()))
        .copied()
        .unwrap_or(0)
}

#[test]
fn compact_builder_validates_eager_family_only() {
    let base = || {
        ContentSpec::builder(pack_spec())
            .file("items", "data/items.json")
            .merged_dir("dialogue", "data/dialogue", "json")
            .each_file("maps", "maps", "json")
    };
    let ok = base().compact("maps").build().expect("valid compact");
    assert!(ok.is_compact("maps"));
    assert_eq!(ok.docs(), base().build().unwrap().docs());
    assert!(!ok.is_compact("items"));

    assert_eq!(
        base().compact("missing").build().unwrap_err(),
        ContentSpecError::UnknownDoc("missing".into())
    );
    assert_eq!(
        base().compact("items").build().unwrap_err(),
        ContentSpecError::NotAFamily("items".into())
    );
    assert_eq!(
        base().compact("dialogue").build().unwrap_err(),
        ContentSpecError::NotAFamily("dialogue".into())
    );
    assert_eq!(
        base().lazy("maps").compact("maps").build().unwrap_err(),
        ContentSpecError::CompactOnLazy("maps".into())
    );
    assert_eq!(
        base().compact("maps").lazy("maps").build().unwrap_err(),
        ContentSpecError::CompactOnLazy("maps".into())
    );
}

#[test]
fn compact_matches_non_compact_for_exact_numbers_ordering_extras_and_any() {
    let nested_table = TableSpec {
        name: None,
        key: KeyTy::int(3),
        encoding: Encoding::KeyedArray {
            key_fields: vec!["id".into()],
            order: Order::Stable,
        },
        rows: Rows::Uniform(Ty::Struct(StructTy::of(vec![(
            "label",
            FieldDef::req(Ty::Str {
                max_chars: 16,
                charset: None,
            }),
        )]))),
        add: true,
        delete: true,
        min_rows: 0,
        max_rows: None,
    };
    let make_spec = |floats: FloatPolicy, compact: bool| {
        let mut fields = vec![
            (
                "name",
                FieldDef::req(Ty::Str {
                    max_chars: 16,
                    charset: None,
                }),
            ),
            (
                "count",
                FieldDef::req(Ty::Int {
                    min: -100,
                    max: 100,
                }),
            ),
            (
                "tags",
                FieldDef::req(Ty::Set(Box::new(Ty::Int { min: 0, max: 100 }))),
            ),
            (
                "entries",
                FieldDef::req(Ty::Table(Box::new(nested_table.clone()))),
            ),
            ("opaque", FieldDef::req(Ty::Any)),
        ];
        if let FloatPolicy::Allow { width } = floats {
            let bound = match width {
                FloatWidth::F32 => 1e6,
                FloatWidth::F64 => 1e308,
            };
            fields.push((
                "ratio",
                FieldDef::req(Ty::Float {
                    min: -bound,
                    max: bound,
                }),
            ));
            fields.push((
                "scale",
                FieldDef::opt(Ty::Float {
                    min: -bound,
                    max: bound,
                }),
            ));
        }
        let doc = DocSpec {
            root: Ty::Struct(StructTy::of(fields)),
            floats,
            layout: Layout::File,
            extras: Extras::KeepFromRoot,
        };
        let pack = PackSpec {
            docs: BTreeMap::from([("maps".into(), doc)]),
            budgets: Vec::new(),
        };
        let b = ContentSpec::builder(pack)
            .each_file("maps", "maps", "json")
            .open_family("maps");
        if compact { b.compact("maps") } else { b }
            .build()
            .expect("spec")
    };

    // Depth-128 nested array inside `opaque` (2 outer objects + 126 arrays = kit_diag::MAX_DEPTH).
    let depth_126 = format!("{}{}", "[".repeat(126), "]".repeat(126));
    let float_doc = format!(
        r#"{{
  "name": "float_map",
  "count": 12.0,
  "ratio": -0.0,
  "scale": 0.123456789012345,
  "tags": [30, 5, 12],
  "entries": [
    {{"id": 9, "label": "nine", "_row_extra": 1.0000000000000002}},
    {{"id": 2, "label": "two"}}
  ],
  "opaque": {{
    "neg_zero_int": -0,
    "neg_zero_float": -0.0,
    "int_one": 1,
    "float_one": 1.0,
    "tricky": 0.30000000000000004,
    "subnormal": 5e-324,
    "max_f64": 1.7976931348623157e308,
    "min_i64": -9223372036854775808,
    "max_u64": 18446744073709551615,
    "deep": {depth_126}
  }},
  "_root_extra": {{"keep": true, "pi_ish": 0.1}}
}}"#
    );
    let strict_doc = r#"{
  "name": "strict_map",
  "count": -0,
  "tags": [9, 1, 4],
  "entries": [
    {"id": 7, "label": "seven"},
    {"id": 3, "label": "three"}
  ],
  "opaque": {
    "zero": -0,
    "min_i64": -9223372036854775808,
    "max_u64": 18446744073709551615,
    "cells": [{"tile": 1, "palette": 2, "flip_x": false, "flip_y": true, "high_priority": false}]
  },
  "_meta": [1, 2, 3]
}"#;

    for (floats, body) in [
        (
            FloatPolicy::Allow {
                width: FloatWidth::F64,
            },
            float_doc.as_str(),
        ),
        (
            FloatPolicy::Allow {
                width: FloatWidth::F32,
            },
            float_doc.as_str(),
        ),
        (FloatPolicy::Disallow, strict_doc),
    ] {
        let root_src = MemorySource::new("root")
            .with("mod.json", manifest("base", "base", json!({})))
            .with("maps/a.json", body)
            .with("maps/b.json", body);
        let patch_src = overlay(
            "mod1",
            json!({}),
            &[
                (
                    "patches/maps/b.json",
                    if floats.allows_floats() {
                        r#"{"count": 77, "entries": {"$delete": [2]}, "tags": {"$remove": [5]}}"#
                    } else {
                        r#"{"count": 77, "entries": {"$delete": [3]}, "tags": {"$remove": [1]}}"#
                    },
                ),
                (
                    "patches/maps/added.json",
                    if floats.allows_floats() {
                        r#"{"name":"added","count":1,"ratio":0.5,"tags":[2,1],"entries":[],"opaque":{"ok":true}}"#
                    } else {
                        r#"{"name":"added","count":1,"tags":[2,1],"entries":[],"opaque":{"ok":true}}"#
                    },
                ),
            ],
        );

        let mut s_plain = SourceMap::new();
        let r_plain = open(root_src.clone(), &mut s_plain);
        let p_plain = open(patch_src.clone(), &mut s_plain);
        let plain = load(
            &make_spec(floats, false),
            &[&r_plain, &p_plain],
            &LoadOptions::default(),
            &mut s_plain,
        )
        .expect("plain loads");

        let mut s_compact = SourceMap::new();
        let r_compact = open(root_src, &mut s_compact);
        let p_compact = open(patch_src, &mut s_compact);
        let compact = load(
            &make_spec(floats, true),
            &[&r_compact, &p_compact],
            &LoadOptions::default(),
            &mut s_compact,
        )
        .expect("compact loads");

        assert_eq!(
            compact.doc_names().collect::<Vec<_>>(),
            plain.doc_names().collect::<Vec<_>>()
        );
        let paths = |name| {
            compact
                .document_sources(name)
                .map(|id| s_compact.file(id).unwrap().path.as_str())
                .collect::<Vec<_>>()
        };
        assert_eq!(paths("maps/a.json"), ["maps/a.json"]);
        assert_eq!(paths("maps/b.json"), ["maps/b.json", "patches/maps/b.json"]);
        assert_eq!(paths("maps/added.json"), ["patches/maps/added.json"]);
        assert!(paths("maps/missing.json").is_empty());
        assert_eq!(compact.history().len(), plain.history().len());
        assert!(compact.history().len() >= 2, "records delete + remove");
        let deleted_key = if floats.allows_floats() {
            Key::int(2)
        } else {
            Key::int(3)
        };
        let table_path = [Seg::Doc("maps/b.json".into()), Seg::Field("entries".into())];
        assert_eq!(
            compact.history().deleted_by(&table_path, &deleted_key),
            plain.history().deleted_by(&table_path, &deleted_key)
        );
        assert_eq!(
            format!("{:?}", compact.history()),
            format!("{:?}", plain.history())
        );
        assert_eq!(compact.conflicts(), plain.conflicts());

        for name in ["maps/a.json", "maps/b.json", "maps/added.json"] {
            // Call `.value()` BEFORE `.get()` so ephemeral path is exercised.
            let cv = compact.value(name).expect("compact value");
            let pv = plain.value(name).expect("plain value");
            assert_eq!(cv, pv, "{floats:?} {name} value");

            let cn = compact.get(name).expect("compact get");
            let pn = plain.get(name).expect("plain get");
            assert_eq!(cn, pn, "{floats:?} {name} node");
            // Second `.get()` hits OnceLock and returns the exact same reference.
            assert!(std::ptr::eq(cn, compact.get(name).expect("cached")));
            assert_eq!(compact.value(name).expect("after get"), pv);

            // Check Node::Any(Value) bit-exact numbers when floats are allowed.
            if floats.allows_floats() && name == "maps/a.json" {
                let Node::Struct(fields) = cn else {
                    panic!("struct");
                };
                let Node::Any(opaque) = &fields["opaque"] else {
                    panic!("Node::Any(Value)");
                };
                assert_eq!(
                    opaque["neg_zero_float"].as_f64().unwrap().to_bits(),
                    (-0.0_f64).to_bits()
                );
                assert_eq!(opaque["neg_zero_int"].as_u64(), Some(0));
                assert_eq!(opaque["int_one"].as_u64(), Some(1));
                assert!(opaque["float_one"].as_u64().is_none());
                assert_eq!(opaque["float_one"].as_f64(), Some(1.0));
                assert_eq!(
                    opaque["tricky"].as_f64().unwrap().to_bits(),
                    (0.30000000000000004_f64).to_bits()
                );
                assert_eq!(
                    opaque["subnormal"].as_f64().unwrap().to_bits(),
                    (5e-324_f64).to_bits()
                );
                assert_eq!(
                    opaque["max_f64"].as_f64().unwrap().to_bits(),
                    f64::MAX.to_bits()
                );
                assert_eq!(opaque["min_i64"].as_i64(), Some(i64::MIN));
                assert_eq!(opaque["max_u64"].as_u64(), Some(u64::MAX));
            }
        }
    }
}

#[derive(Debug)]
struct ForbidPaletteRule(i64);

impl Rule for ForbidPaletteRule {
    fn check(&self, cx: &RuleCx<'_>) -> Vec<Finding> {
        if cx.spec != "maps" {
            return Vec::new();
        }
        let Node::Struct(fields) = cx.node else {
            return Vec::new();
        };
        if fields.get("palette") == Some(&Node::Prim(json!(self.0))) {
            return vec![Finding {
                at: vec![Seg::Field("palette".into())],
                message: format!("palette {} forbidden", self.0),
            }];
        }
        Vec::new()
    }
}

#[test]
fn eager_compact_family_checks_refs_and_rules_even_when_eager_table_sorts_later() {
    // Name the eager table `z_items` so it sorts AFTER `maps/*.json`.
    let mut pack = pack_spec();
    let mut items_doc = pack.docs.remove("items").expect("items");
    if let Ty::Table(ref mut t) = items_doc.root {
        t.name = Some("z_items".into());
        if let Rows::Uniform(Ty::Struct(ref mut s)) = t.rows {
            s.fields.remove("upgrade");
            s.fields.remove("bundle");
        }
    }
    pack.docs.remove("dialogue");
    let maps_doc = pack.docs.get_mut("maps").expect("maps");
    if let Ty::Struct(ref mut s) = maps_doc.root {
        s.fields.insert(
            "chest".into(),
            FieldDef::opt(Ty::Ref {
                table: "z_items".into(),
                key: KeyTy::int(3),
            }),
        );
    }
    pack.docs.insert("z_items".into(), items_doc);

    let spec = ContentSpec::builder(pack)
        .file("z_items", "data/z_items.json")
        .each_file("maps", "maps", "json")
        .compact("maps")
        .build()
        .expect("spec");

    let root = MemorySource::new("root")
        .with("mod.json", manifest("base", "base", json!({})))
        .with(
            "data/z_items.json",
            r#"[{"id": 1, "name": "Herb", "price": 10}]"#,
        )
        .with(
            "maps/cave.json",
            "{\n  \"name\": \"cave\",\n  \"palette\": 7,\n  \"chest\": 99,\n  \"tiles\": [[1]]\n}",
        );

    let mut sources = SourceMap::new();
    let root_pack = open(root, &mut sources);
    let options = LoadOptions {
        rules: vec![Arc::new(ForbidPaletteRule(7))],
        ..LoadOptions::default()
    };
    let report = load(&spec, &[&root_pack], &options, &mut sources).expect_err("must fail");
    assert_eq!(report.errors.len(), 2, "{report:?}");
    assert!(report.errors.iter().any(|e| matches!(
        &*e.kind,
        KitPackErrorKind::Constraint(Violation::DanglingRef { .. })
    ) && e.pointer() == "/chest"));
    assert!(report.errors.iter().any(|e| matches!(
        &*e.kind,
        KitPackErrorKind::Constraint(Violation::Rule { .. })
    ) && e.pointer() == "/palette"));
    let rendered = report.render(&sources);
    assert!(rendered.contains("root/maps/cave.json:4:12"), "{rendered}");
    assert!(rendered.contains("root/maps/cave.json:3:14"), "{rendered}");
    assert_eq!(parses(&sources, "root", "maps/cave.json"), 1);
}

#[test]
fn silent_source_mutation_preserves_prior_bytes_and_reload_diagnostics_without_rereads() {
    let cave_original =
        "{\n  \"name\": \"cave\",\n  \"palette\": 7,\n  \"chest\": 2,\n  \"tiles\": [[3]]\n}";
    let root_mem = root_source().with("maps/cave.json", cave_original);
    let root_src = Arc::new(CountingMutableSource::from_memory(&root_mem));
    let mod_mem = overlay(
        "tweaks",
        json!({}),
        &[("patches/maps/field.json", r#"{"palette": 9}"#)],
    );
    let mod_src = Arc::new(CountingMutableSource::from_memory(&mod_mem));

    let spec = eager_maps_spec(true, true);
    let mut sources = SourceMap::new();
    let root = open_pack::<TestExt>(root_src.clone(), &mut sources).expect("root");
    let tweaks = open_pack::<TestExt>(mod_src.clone(), &mut sources).expect("mod");

    let mut content = load(
        &spec,
        &[&root, &tweaks],
        &LoadOptions::default(),
        &mut sources,
    )
    .expect("loads");
    assert_eq!(root_src.read_count("maps/cave.json"), 1);
    assert_eq!(parses(&sources, "root", "maps/cave.json"), 1);

    // Silently mutate AND remove `maps/cave.json` behind the loader's back.
    root_src.set(
        "maps/cave.json",
        "{\n\"name\": \"corrupted_on_disk_not_reloaded\"\n",
    );

    let cave = content
        .document_sources("maps/cave.json")
        .next_back()
        .unwrap();
    assert_eq!(sources.file(cave).unwrap().text, cave_original);
    assert_eq!(root_src.read_count("maps/cave.json"), 1);

    // Ephemeral `.decode_as()`, `.value()`, `.get()`, and `.doc()` MUST return
    // prior bytes with ZERO rereads from the mutable source.
    let decoded: Value = content
        .decode_as("maps/cave.json")
        .expect("decode_as before get");
    assert_eq!(decoded["name"], json!("cave"));
    assert_eq!(decoded["chest"], json!(2));
    assert_eq!(root_src.read_count("maps/cave.json"), 1);

    let Some(DocWire::File(val)) = content.value("maps/cave.json") else {
        panic!("file value");
    };
    assert_eq!(val["name"], json!("cave"));
    assert_eq!(val["chest"], json!(2));
    assert_eq!(root_src.read_count("maps/cave.json"), 1);

    let node = content.get("maps/cave.json").expect("get").clone();
    assert_eq!(
        content.doc("maps/cave.json", &mut sources).expect("doc"),
        &node
    );
    assert_eq!(root_src.read_count("maps/cave.json"), 1);
    assert_eq!(parses(&sources, "root", "maps/cave.json"), 1);

    // Remove the file completely from the underlying source.
    root_src.remove("maps/cave.json");

    // Reloading `data/items.json` to delete item 2 must detect the dangling
    // ref in `maps/cave.json`, locate it at the PRIOR file's line/col (4:12),
    // and never reread `maps/cave.json`!
    root_src.set(
        "data/items.json",
        r#"[{"id": 1, "name": "Herb", "price": 10, "sprite": 3}, {"id": 3, "name": "Kit", "price": 20, "upgrade": 1}]"#,
    );
    let items_path = RelPath::parse("data/items.json").expect("path");
    let report = content
        .reload(&root.manifest.id, &items_path, &mut sources)
        .expect_err("cave chest dangles");
    assert_eq!(root_src.read_count("maps/cave.json"), 1);
    assert_eq!(parses(&sources, "root", "maps/cave.json"), 1);
    assert!(report.errors.iter().any(|e| {
        matches!(
            &*e.kind,
            KitPackErrorKind::Constraint(Violation::DanglingRef { at, .. })
                if format!("{at:?}").contains("maps/cave.json")
        ) && e.pointer() == "/chest"
    }));
    let rendered = report.render(&sources);
    assert!(rendered.contains("root/maps/cave.json:4:12"), "{rendered}");

    // Adding an overlay patch to unpatched `maps/cave.json` via reload uses
    // the prior compact base snapshot (never rereads root `maps/cave.json`).
    mod_src.set("patches/maps/cave.json", r#"{"shift": 5}"#);
    let patch_path = RelPath::parse("patches/maps/cave.json").expect("path");
    let reloaded = content
        .reload(&tweaks.manifest.id, &patch_path, &mut sources)
        .expect("patch reloads onto compact base");
    assert_eq!(reloaded, Reloaded::Recomposed("maps/cave.json".into()));
    assert_eq!(root_src.read_count("maps/cave.json"), 1);
    assert_eq!(parses(&sources, "root", "maps/cave.json"), 1);
    let Some(DocWire::File(patched_cave)) = content.value("maps/cave.json") else {
        panic!("value");
    };
    assert_eq!(patched_cave["palette"], json!(12));

    // A broken reload of the root base file itself fails with new location and
    // rolls back to prior bytes.
    root_src.set(
        "maps/field.json",
        "{\n  \"name\": \"field\",\n  \"palette\": \"bad\",\n  \"tiles\": [[0]]\n}",
    );
    let field_path = RelPath::parse("maps/field.json").expect("path");
    let report = content
        .reload(&root.manifest.id, &field_path, &mut sources)
        .expect_err("bad palette");
    assert_eq!(root_src.read_count("maps/field.json"), 2);
    assert!(matches!(
        &*report.errors[0].kind,
        KitPackErrorKind::Patch(PatchErrorKind::WrongType(_))
    ));
    assert!(
        report
            .render(&sources)
            .contains("root/maps/field.json:3:14"),
        "{}",
        report.render(&sources)
    );
    let Some(DocWire::File(still_prior)) = content.value("maps/field.json") else {
        panic!("prior field");
    };
    assert_eq!(still_prior["palette"], json!(9));

    // A valid reload of an unpatched compact root file updates `get()` and `value()`.
    let cave_v2 = r#"{"name": "cave_v2", "palette": 20, "chest": 2, "tiles": [[3]]}"#;
    root_src.set("maps/cave.json", cave_v2);
    let cave_path = RelPath::parse("maps/cave.json").expect("path");
    content
        .reload(&root.manifest.id, &cave_path, &mut sources)
        .expect("reloads cave");
    assert_eq!(root_src.read_count("maps/cave.json"), 2);
    assert_eq!(parses(&sources, "root", "maps/cave.json"), 2);
    let Some(DocWire::File(updated)) = content.value("maps/cave.json") else {
        panic!("updated");
    };
    assert_eq!(updated["name"], json!("cave_v2"));
    assert_eq!(updated["palette"], json!(25)); // 20 + shift 5
}

#[test]
fn load_checked_matches_check_and_parses_each_file_once() {
    // Check lazy maps eagerly, then request them without parsing any source twice.
    let mut sources = SourceMap::new();
    let root = open(root_source(), &mut sources);
    let mut content = load_checked(
        &content_spec(),
        &[&root],
        &LoadOptions::default(),
        &mut sources,
    )
    .expect("load_checked ok");
    assert!(content.get("maps/cave.json").is_none());
    assert!(content.get("maps/field.json").is_none());
    content
        .compose_all(&mut sources)
        .expect("compose checked maps");
    assert!(content.doc_names().all(|(_, composed)| composed));
    assert!(content.get("maps/cave.json").is_some());
    assert!(content.get("maps/field.json").is_some());
    assert!(
        sources.parse_counts().values().all(|&n| n == 1),
        "{:?}",
        sources.parse_counts()
    );

    // 2. Invalid pack with both eager and lazy errors: load_checked reports
    // identical errors to check.
    let files = [
        ("patches/data/items.json", r#"{"2": {"price": "x"}}"#),
        (
            "patches/maps/cave.json",
            r#"{"tiles": {"cells": [[5, 0, 1]]}}"#,
        ),
        ("patches/maps/field.json", r#"{"palette": "x"}"#),
    ];
    let mut s1 = SourceMap::new();
    let r1 = open(root_source(), &mut s1);
    let m1 = open(overlay("mixed", json!({}), &files), &mut s1);
    let err_checked = check(
        &content_spec(),
        &[&r1, &m1],
        &LoadOptions::default(),
        &mut s1,
    );

    let mut s2 = SourceMap::new();
    let r2 = open(root_source(), &mut s2);
    let m2 = open(overlay("mixed", json!({}), &files), &mut s2);
    let err_load_checked = load_checked(
        &content_spec(),
        &[&r2, &m2],
        &LoadOptions::default(),
        &mut s2,
    )
    .expect_err("must fail");

    assert_eq!(err_load_checked.render(&s2), err_checked.render(&s1));
}

#[test]
fn one_rule_visit_per_member_in_each_validation_pass() {
    #[derive(Debug, Default)]
    struct Visits(RwLock<BTreeMap<String, u32>>);
    impl Rule for Visits {
        fn check(&self, cx: &RuleCx<'_>) -> Vec<Finding> {
            if cx.spec == "maps" {
                assert!(cx.doc.starts_with("maps/"));
                *self.0.write().unwrap().entry(cx.doc.into()).or_default() += 1;
            }
            Vec::new()
        }
    }

    for compact in [false, true] {
        let mut sources = SourceMap::new();
        let root = open(root_source(), &mut sources);
        let visits = Arc::new(Visits::default());
        let options = LoadOptions {
            rules: vec![visits.clone()],
            ..LoadOptions::default()
        };
        let spec = eager_maps_spec(compact, true);
        let mut content = load_checked(&spec, &[&root], &options, &mut sources).unwrap();
        let expect_passes = |count| {
            assert_eq!(
                *visits.0.read().unwrap(),
                BTreeMap::from([
                    ("maps/cave.json".to_owned(), count),
                    ("maps/field.json".to_owned(), count),
                ]),
                "compact={compact}"
            );
        };
        expect_passes(1);
        // Mix an exported value with a retained borrow. Both must be checked
        // again when the referenced table changes, with no extra source read.
        assert!(content.value("maps/cave.json").is_some());
        assert!(content.get("maps/field.json").is_some());
        expect_passes(1);
        content
            .reload(
                &root.manifest.id,
                &RelPath::parse("data/items.json").unwrap(),
                &mut sources,
            )
            .unwrap();
        expect_passes(2);
        for name in ["maps/cave.json", "maps/field.json"] {
            assert_eq!(parses(&sources, "root", name), 1);
        }
    }
}

#[path = "compact_family/decode.rs"]
mod decode;
