//! Synthetic fixture spec shared by the test crates. Every shape the kit
//! supports appears here: area-of-effect geometry and phase triggers as
//! tagged unions, stable, dense, map and directory tables, sets, grids,
//! ladders, references, budgets and text keys. Every record, key, bound and value is
//! invented.
#![allow(dead_code)]

use kit_pack::apply::{ApplyCx, History};
use kit_pack::compose::{
    ComposeError, Composed, DocWire, ModInput, Pack, Provenance, apply_doc, compose, decode_doc,
    decode_pack, diff_doc, doc_patch_to_wire, encode_doc, parse_doc_patch,
};
use kit_pack::error::PatchErrorKind;
use kit_pack::error::SegRef;
use kit_pack::key::{AtomTy, KeyTy};
use kit_pack::node::Node;
use kit_pack::num::{FloatPolicy, FloatWidth};
use kit_pack::provenance::Off;
use kit_pack::testkit::generate::{Gen, Rng};
use kit_pack::ty::{
    Budget, BudgetPart, DocSpec, Encoding, Extras, FieldDef, Layout, Order, PackSpec, Rows,
    SlotClass, StructTy, TableSpec, Ty, UnionTy, validate_spec,
};
use proptest::test_runner::Config;
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};

pub const CAP: &str = "engine-patch";
pub const DIR_FILES: &[&str] = &["a.json", "b.json", "c.json"];

pub fn lenient() -> FloatPolicy {
    FloatPolicy::Allow {
        width: FloatWidth::F32,
    }
}

pub fn config(cases: u32) -> Config {
    Config {
        cases,
        failure_persistence: None,
        ..Config::default()
    }
}

pub fn caps(with_cap: bool) -> BTreeSet<String> {
    if with_cap {
        BTreeSet::from([CAP.to_owned()])
    } else {
        BTreeSet::new()
    }
}

/// A synthetic 16-step closed rating ladder.
pub fn ladder() -> Ty {
    Ty::Ladder((0..16).map(|i| 3 + i * 6).collect())
}

pub fn int(min: i64, max: i64) -> Ty {
    Ty::Int { min, max }
}

pub fn s(max_chars: u32) -> Ty {
    Ty::Str {
        max_chars,
        charset: None,
    }
}

pub fn strukt(fields: Vec<(&str, FieldDef)>) -> Ty {
    Ty::Struct(StructTy::of(fields))
}

pub fn union(tag: &str, variants: Vec<(&str, Vec<(&str, FieldDef)>)>) -> Ty {
    Ty::Union(UnionTy {
        kind_field: tag.to_owned(),
        variants: variants
            .into_iter()
            .map(|(n, f)| (n.to_owned(), StructTy::of(f)))
            .collect(),
    })
}

/// Area-of-effect geometry: tag `shape`, variants with and without payloads.
pub fn aoe() -> Ty {
    let px = || FieldDef::req(int(0, 4095));
    union(
        "shape",
        vec![
            ("single", vec![]),
            ("circle", vec![("radius_px", px())]),
            ("line", vec![("width_px", px())]),
            ("caster_ring", vec![("radius_px", px())]),
            ("all_screen", vec![]),
        ],
    )
}

/// Phase trigger: tag `kind`.
pub fn trigger() -> Ty {
    union(
        "kind",
        vec![
            ("on_defeat", vec![]),
            (
                "hp_at_or_below_pct",
                vec![("pct", FieldDef::req(int(0, 100)))],
            ),
            ("after_turns", vec![("turns", FieldDef::req(int(0, 65535)))]),
            ("multipart_parts_dead", vec![]),
        ],
    )
}

pub fn table(
    name: Option<&str>,
    key: KeyTy,
    encoding: Encoding,
    rows: Rows,
    add: bool,
    delete: bool,
) -> Ty {
    Ty::Table(Box::new(TableSpec {
        name: name.map(str::to_owned),
        key,
        encoding,
        rows,
        add,
        delete,
        min_rows: 0,
        max_rows: None,
    }))
}

pub fn keyed(field: &str, order: Order) -> Encoding {
    Encoding::KeyedArray {
        key_fields: vec![field.to_owned()],
        order,
    }
}

pub fn item_ref() -> Ty {
    Ty::Ref {
        table: "items".into(),
        key: KeyTy::int(4),
    }
}

pub fn monster_row(floats: FloatPolicy) -> Ty {
    let mut fields = vec![
        ("hp", FieldDef::req(int(1, 65535))),
        ("name", FieldDef::req(s(12))),
        (
            "element",
            FieldDef::req(Ty::Enum(vec!["fire".into(), "ice".into(), "wind".into()])),
        ),
        ("rating", FieldDef::req(ladder())),
        ("aoe", FieldDef::req(aoe())),
        ("trigger", FieldDef::opt(Ty::Nullable(Box::new(trigger())))),
        ("tags", FieldDef::opt(Ty::Set(Box::new(s(8))))),
        (
            "drops",
            FieldDef::opt(Ty::List {
                item: Box::new(item_ref()),
                max_items: 4,
            }),
        ),
        ("loot", FieldDef::opt(item_ref())),
        ("nickname", FieldDef::opt(Ty::Nullable(Box::new(s(8))))),
        ("formation", FieldDef::opt(int(0, 255)).read_only()),
        ("ai_script", FieldDef::opt(int(0, 255)).gated(CAP)),
        (
            "stats",
            FieldDef::req(strukt(vec![
                ("atk", FieldDef::req(int(0, 999))),
                ("def", FieldDef::opt(int(0, 999))),
            ])),
        ),
        (
            "phases",
            FieldDef::opt(table(
                None,
                KeyTy::int(2),
                keyed("index", Order::Dense),
                Rows::Uniform(strukt(vec![
                    ("hp_pct", FieldDef::req(int(0, 100))),
                    ("banner", FieldDef::opt(s(10))),
                ])),
                true,
                true,
            )),
        ),
        (
            "arena",
            FieldDef::opt(Ty::Grid {
                cell: Box::new(int(0, 15)),
                max_dim: 8,
            }),
        ),
        ("lore", FieldDef::opt(Ty::Any)),
    ];
    if floats.allows_floats() {
        fields.push((
            "speed",
            FieldDef::req(Ty::Float {
                min: 0.0,
                max: 100.0,
            }),
        ));
    }
    strukt(fields)
}

pub fn spec(floats: FloatPolicy) -> PackSpec {
    let doc = |root: Ty| DocSpec {
        root,
        floats,
        layout: Layout::File,
        extras: Extras::Refuse,
    };
    let mut docs = BTreeMap::new();
    docs.insert(
        "items".to_owned(),
        doc(table(
            Some("items"),
            KeyTy::int(4),
            keyed("id", Order::Stable),
            Rows::Uniform(strukt(vec![
                ("name", FieldDef::req(s(24))),
                ("price", FieldDef::req(int(0, 65535))),
                ("sku", FieldDef::opt(int(0, 9999)).read_only()),
                (
                    "tags",
                    FieldDef::opt(Ty::Set(Box::new(Ty::Enum(vec![
                        "rare".into(),
                        "cursed".into(),
                        "quest".into(),
                    ])))),
                ),
            ])),
            true,
            true,
        )),
    );
    docs.insert(
        "monsters".to_owned(),
        doc(strukt(vec![
            ("version", FieldDef::req(int(0, 99))),
            (
                "monsters",
                FieldDef::req(table(
                    Some("monsters"),
                    KeyTy::str(16),
                    Encoding::MapObject,
                    Rows::Uniform(monster_row(floats)),
                    true,
                    true,
                )),
            ),
        ])),
    );
    let slot = |fields: Vec<&str>| {
        strukt(
            fields
                .into_iter()
                .map(|f| (f, FieldDef::req(ladder())))
                .collect(),
        )
    };
    docs.insert(
        "roster".to_owned(),
        doc(table(
            Some("roster"),
            KeyTy::int(2),
            Encoding::KeyedArray {
                key_fields: vec![],
                order: Order::Dense,
            },
            Rows::BySlot(vec![
                SlotClass {
                    first: 0,
                    last: 1,
                    row: slot(vec!["arm", "accuracy"]),
                },
                SlotClass {
                    first: 2,
                    last: 4,
                    row: slot(vec!["speed", "hands"]),
                },
                SlotClass {
                    first: 5,
                    last: 5,
                    row: slot(vec!["kick_power"]),
                },
            ]),
            false,
            false,
        )),
    );
    let squad_key = KeyTy(vec![AtomTy::Str { max_len: 8 }, AtomTy::Int { digits: 2 }]);
    docs.insert(
        "squads".to_owned(),
        doc(table(
            Some("squads"),
            squad_key.clone(),
            Encoding::MapObject,
            Rows::Uniform(strukt(vec![
                ("player_name", FieldDef::req(s(16))),
                ("face", FieldDef::opt(int(0, 199))),
            ])),
            true,
            true,
        )),
    );
    docs.insert(
        "honors".to_owned(),
        doc(table(
            Some("honors"),
            KeyTy::int(2),
            Encoding::KeyedArray {
                key_fields: vec![],
                order: Order::Dense,
            },
            Rows::Uniform(strukt(vec![(
                "pick",
                FieldDef::req(Ty::Ref {
                    table: "squads".into(),
                    key: squad_key,
                }),
            )])),
            true,
            true,
        )),
    );
    docs.insert(
        "dialogue".to_owned(),
        DocSpec {
            root: table(
                Some("dialogue"),
                KeyTy::str(32),
                Encoding::MapObject,
                Rows::Uniform(strukt(vec![
                    ("speaker", FieldDef::req(s(16))),
                    (
                        "lines",
                        FieldDef::req(Ty::List {
                            item: Box::new(s(40)),
                            max_items: 6,
                        }),
                    ),
                    (
                        "portrait",
                        FieldDef::opt(Ty::Nullable(Box::new(int(0, 63)))),
                    ),
                ])),
                true,
                true,
            ),
            floats,
            layout: Layout::Dir,
            extras: Extras::Refuse,
        },
    );
    // Text keys: names, paths and glyphs outside the identifier grammar.
    docs.insert(
        "glyphs".to_owned(),
        doc(table(
            Some("glyphs"),
            KeyTy::text(4),
            Encoding::MapObject,
            Rows::Uniform(strukt(vec![
                ("width", FieldDef::req(int(0, 15))),
                ("label", FieldDef::opt(s(8))),
            ])),
            true,
            true,
        )),
    );
    docs.insert(
        "files".to_owned(),
        doc(table(
            Some("files"),
            KeyTy::text(24),
            keyed("path", Order::Stable),
            Rows::Uniform(strukt(vec![("size", FieldDef::req(int(0, 9999)))])),
            true,
            true,
        )),
    );
    let spec = PackSpec {
        docs,
        budgets: vec![Budget {
            name: "player names".into(),
            parts: vec![BudgetPart::field("squads", "player_name", 1)],
            max_bytes: 40,
        }],
    };
    validate_spec(&spec).expect("fixture spec is valid");
    spec
}

pub fn seeded<'a>(seed: u64, floats: FloatPolicy, caps: &'a BTreeSet<String>) -> Gen<'a> {
    Gen {
        rng: Rng::new(seed),
        floats,
        caps,
    }
}

/// A random valid pack.
pub fn gen_pack(spec: &PackSpec, g: &mut Gen<'_>) -> Pack {
    let mut docs = BTreeMap::new();
    for (name, doc) in &spec.docs {
        let node = match (&doc.root, doc.layout) {
            (Ty::Table(t), Layout::Dir) => Node::Table(g.table(t, false, DIR_FILES)),
            (root, _) => g.node(root),
        };
        docs.insert(name.clone(), node);
    }
    Pack { docs }
}

/// A spec-legal mutation of every document.
pub fn mutate_pack(spec: &PackSpec, pack: &Pack, g: &mut Gen<'_>) -> Pack {
    let docs = pack
        .docs
        .iter()
        .map(|(name, node)| (name.clone(), g.mutate(&spec.docs[name].root, node)))
        .collect();
    Pack { docs }
}

/// Wire form of every document.
pub fn wire(spec: &PackSpec, pack: &Pack) -> BTreeMap<String, DocWire> {
    pack.docs
        .iter()
        .map(|(name, n)| (name.clone(), encode_doc(&spec.docs[name], n)))
        .collect()
}

/// Decodes a wire pack, panicking with the error (tests only).
pub fn decode_all(spec: &PackSpec, w: &BTreeMap<String, DocWire>) -> Pack {
    let docs = w
        .iter()
        .map(|(name, d)| {
            let node =
                decode_doc(&spec.docs[name], d).unwrap_or_else(|e| panic!("decode {name}: {e}"));
            (name.clone(), node)
        })
        .collect();
    Pack { docs }
}

pub fn file_mod(id: &str, depends: &[&str], patches: Vec<(&str, Value)>) -> ModInput {
    ModInput {
        id: id.to_owned(),
        depends: depends.iter().map(|d| (*d).to_owned()).collect(),
        requires: Vec::new(),
        patches: patches
            .into_iter()
            .map(|(doc, v)| (doc.to_owned(), DocWire::File(v)))
            .collect(),
    }
}

/// Base monsters document (two records).
pub fn monsters_base(floats: FloatPolicy) -> Value {
    let mut slime = json!({
        "hp": 10, "name": "Slime", "element": "ice", "rating": 9,
        "aoe": {"shape": "circle", "radius_px": 12},
        "trigger": {"kind": "hp_at_or_below_pct", "pct": 50},
        "tags": ["blob", "wet"], "nickname": "goo", "formation": 3,
        "stats": {"atk": 5, "def": 2},
        "phases": [{"index": 0, "hp_pct": 100}, {"index": 1, "hp_pct": 50}],
        "arena": [[0, 0, 0], [0, 1, 0]]
    });
    let mut bat = json!({
        "hp": 7, "name": "Bat", "element": "wind", "rating": 15,
        "aoe": {"shape": "single"}, "stats": {"atk": 3}
    });
    if floats.allows_floats() {
        slime["speed"] = json!(1.5);
        bat["speed"] = json!(9.25);
    }
    json!({"version": 1, "monsters": {"slime": slime, "bat": bat}})
}

pub fn items_base() -> Value {
    json!([
        {"id": 1, "name": "Herb", "price": 10},
        {"id": 7, "name": "Sword", "price": 300, "tags": ["rare"]},
        {"id": 3, "name": "Map", "price": 1}
    ])
}

pub fn pack_of(spec: &PackSpec, docs: Vec<(&str, Value)>) -> Pack {
    let wire = docs
        .into_iter()
        .map(|(n, v)| (n.to_owned(), DocWire::File(v)))
        .collect();
    decode_pack(spec, &wire).expect("base decodes")
}

pub fn run(spec: &PackSpec, base: &Pack, mods: &[ModInput]) -> Result<Composed, ComposeError> {
    compose(spec, base, mods, &caps(true), Provenance::On)
}

pub fn kind_of(r: Result<Composed, ComposeError>) -> PatchErrorKind {
    match r {
        Err(ComposeError::Patch { error, .. }) => error.kind,
        Err(other) => panic!("not a patch error: {other:?}"),
        Ok(_) => panic!("expected an error"),
    }
}

pub fn doc_value(spec: &PackSpec, c: &Composed, name: &str) -> Value {
    match encode_doc(&spec.docs[name], &c.pack.docs[name]) {
        DocWire::File(v) => v,
        DocWire::Dir(_) => panic!("dir doc"),
    }
}

pub fn monster(spec: &PackSpec, c: &Composed, id: &str) -> Value {
    doc_value(spec, c, "monsters")["monsters"][id].clone()
}

pub fn patch_monster(id: &str, mod_id: &str, deps: &[&str], body: Value) -> ModInput {
    file_mod(
        mod_id,
        deps,
        vec![("monsters", json!({"monsters": {id: body}}))],
    )
}

const PROBES: &[&str] = &[
    "1.0",
    "1e2",
    "-0",
    "-0.0",
    "0.5",
    "-1",
    "0",
    "16",
    "65536",
    "9007199254740993",
    "18446744073709551615",
    "\"x\"",
    "\"\"",
    "\"$add\"",
    "\"Bad Key\"",
    "true",
    "null",
    "[]",
    "{}",
    "{\"$unset\": true}",
    "{\"$unset\": false}",
    "[1, 1]",
    "[[0, 0, 1]]",
    "\"line\"",
];
const KEYS: &[&str] = &[
    "bogus",
    "$bogus",
    "$unset",
    "$replace",
    "$add",
    "$delete",
    "$remove",
    "cells",
    "shape",
    "kind",
    "00",
    "Bad",
    "a:b",
    "hp",
    "radius_px",
    "width_px",
    "speed",
    "formation",
    "ai_script",
    "7",
    "slime",
    "north:1",
    "0",
    "5",
];

fn probe(rng: &mut Rng) -> Value {
    serde_json::from_str(PROBES[rng.index(PROBES.len())]).expect("probe parses")
}

/// Applies one random structural mutation somewhere in `v`.
pub fn mutate_json(v: &mut Value, rng: &mut Rng, depth: u32) {
    let descend = depth < 8 && rng.chance(65);
    match v {
        Value::Object(o) if descend && !o.is_empty() => {
            let k = o
                .keys()
                .nth(rng.index(o.len()))
                .cloned()
                .unwrap_or_default();
            if let Some(child) = o.get_mut(&k) {
                mutate_json(child, rng, depth + 1);
            }
            return;
        }
        Value::Array(a) if descend && !a.is_empty() => {
            let i = rng.index(a.len());
            mutate_json(&mut a[i], rng, depth + 1);
            return;
        }
        _ => {}
    }
    match (v, rng.below(5)) {
        (Value::Object(o), 0) if !o.is_empty() => {
            let k = o
                .keys()
                .nth(rng.index(o.len()))
                .cloned()
                .unwrap_or_default();
            o.remove(&k);
        }
        (Value::Object(o), 1 | 2) => {
            o.insert(KEYS[rng.index(KEYS.len())].to_owned(), probe(rng));
        }
        (Value::Array(a), 0) if !a.is_empty() => {
            let i = rng.index(a.len());
            a.push(a[i].clone());
        }
        (Value::Array(a), 1) if !a.is_empty() => {
            a.remove(rng.index(a.len()));
        }
        (Value::Array(a), 2) => a.push(probe(rng)),
        (v, 3) => {
            let inner = v.take();
            *v = match rng.below(3) {
                0 => json!({ "$replace": inner }),
                1 => json!([inner]),
                _ => json!({"$unset": true}),
            };
        }
        (v, _) => *v = probe(rng),
    }
}

/// `diff`, then wire, then parse, then apply: returns the patched document.
pub fn roundtrip_doc(spec: &PackSpec, name: &str, base: &Node, x: &Node, with_cap: bool) -> Node {
    let doc = &spec.docs[name];
    let caps = caps(with_cap);
    let patch = diff_doc(doc, base, x, &caps).unwrap_or_else(|e| panic!("diff {name}: {e}"));
    let Some(patch) = patch else {
        assert_eq!(base, x, "{name}: no patch for different values");
        return base.clone();
    };
    let wire = doc_patch_to_wire(doc, &patch);
    let parsed = parse_doc_patch(doc, &wire, &caps)
        .unwrap_or_else(|e| panic!("parse {name}: {e}\n{wire:?}"));
    assert_eq!(parsed, patch, "{name}: patch AST survives its wire form");
    let mut out = base.clone();
    let mut history = History::default();
    let mut conflicts = Vec::new();
    let mut cx = ApplyCx {
        mod_ix: 0,
        caps: &caps,
        home: None,
        history: &mut history,
        rec: &mut Off,
        conflicts: &mut conflicts,
        path: vec![SegRef::Doc(name)],
    };
    apply_doc(doc, &mut out, &parsed, &mut cx)
        .unwrap_or_else(|e| panic!("apply {name}: {e}\n{wire:?}"));
    out
}
