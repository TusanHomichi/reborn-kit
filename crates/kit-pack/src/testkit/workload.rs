//! A synthetic provenance workload shared by the allocation test and the
//! benchmarks: one large keyed table and six mods whose writes touch a
//! fixed, small set of records whatever the base size.

use crate::apply::History;
use crate::compose::{DocWire, ModInput, Pack, apply_mods, decode_pack, load_order};
use crate::key::KeyTy;
use crate::num::FloatPolicy;
use crate::provenance::{Ledger, Off};
use crate::ty::{
    DocSpec, Encoding, Extras, FieldDef, Layout, Order, PackSpec, Rows, StructTy, TableSpec, Ty,
};
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};
use std::time::Instant;

const KEY_DIGITS: u8 = 7;
/// First key the mods add; base keys stay below it.
pub const ADDED_FROM: i64 = 9_000_000;

fn int(min: i64, max: i64) -> Ty {
    Ty::Int { min, max }
}

/// The workload spec: one stable keyed table of items.
#[must_use]
pub fn spec() -> PackSpec {
    let row = StructTy::of(vec![
        (
            "name",
            FieldDef::req(Ty::Str {
                max_chars: 24,
                charset: None,
            }),
        ),
        ("price", FieldDef::req(int(0, 65_535))),
        (
            "tags",
            FieldDef::opt(Ty::Set(Box::new(Ty::Enum(vec![
                "rare".into(),
                "cursed".into(),
                "quest".into(),
            ])))),
        ),
        (
            "stats",
            FieldDef::req(Ty::Struct(StructTy::of(vec![
                ("atk", FieldDef::req(int(0, 999))),
                ("def", FieldDef::req(int(0, 999))),
            ]))),
        ),
    ]);
    let table = TableSpec {
        name: Some("items".into()),
        key: KeyTy::int(KEY_DIGITS),
        encoding: Encoding::KeyedArray {
            key_fields: vec!["id".into()],
            order: Order::Stable,
        },
        rows: Rows::Uniform(Ty::Struct(row)),
        add: true,
        delete: true,
        min_rows: 0,
        max_rows: None,
    };
    let doc = DocSpec {
        root: Ty::Table(Box::new(table)),
        floats: FloatPolicy::Disallow,
        layout: Layout::File,
        extras: Extras::Refuse,
    };
    PackSpec {
        docs: BTreeMap::from([("items".to_owned(), doc)]),
        budgets: Vec::new(),
    }
}

fn row(id: i64) -> Value {
    json!({
        "id": id,
        "name": format!("item {id}"),
        "price": (id * 37) % 60_000,
        "tags": [],
        "stats": { "atk": id % 900, "def": (id * 7) % 900 },
    })
}

/// A base pack of `records` items.
///
/// # Panics
///
/// If `records` reaches [`ADDED_FROM`].
#[must_use]
pub fn base(spec: &PackSpec, records: i64) -> Pack {
    assert!(
        records < ADDED_FROM,
        "base keys must stay below the added range"
    );
    let rows: Vec<Value> = (0..records).map(row).collect();
    let wire = BTreeMap::from([("items".to_owned(), DocWire::File(Value::Array(rows)))]);
    decode_pack(spec, &wire).expect("workload base decodes")
}

fn edits(range: std::ops::Range<i64>, f: impl Fn(i64) -> Value) -> serde_json::Map<String, Value> {
    range.map(|k| (k.to_string(), f(k))).collect()
}

fn module(id: &str, depends: &[&str], patch: serde_json::Map<String, Value>) -> ModInput {
    ModInput {
        id: id.to_owned(),
        depends: depends.iter().map(|d| (*d).to_owned()).collect(),
        requires: Vec::new(),
        patches: BTreeMap::from([("items".to_owned(), DocWire::File(Value::Object(patch)))]),
    }
}

/// Six mods touching records below 64 (plus 50 added records). Their
/// overlaps produce every conflict kind except `RedundantDelete`.
#[must_use]
pub fn mods() -> Vec<ModInput> {
    let balance = edits(
        0..40,
        |k| json!({ "price": 100 + k, "stats": { "atk": 50 } }),
    );
    let mut rares = edits(10..30, |k| json!({ "price": 900 + k }));
    rares.extend(edits(0..10, |_| json!({ "tags": { "$add": ["rare"] } })));
    let mut rebalance = edits(35..45, |k| json!({ "price": 300 + k }));
    rebalance.extend(edits(50..60, |_| json!({ "stats": { "atk": 70 } })));
    rebalance.insert("5".into(), json!({ "price": 105 }));
    let polish = edits(60..62, |_| json!({ "name": "polished" }));
    let mut purge = serde_json::Map::new();
    purge.insert("$delete".into(), json!((60..64).collect::<Vec<_>>()));
    let mut additions = serde_json::Map::new();
    let added: serde_json::Map<String, Value> = (ADDED_FROM..ADDED_FROM + 50)
        .map(|k| (k.to_string(), without_id(row(k))))
        .collect();
    additions.insert("$add".into(), Value::Object(added));
    vec![
        module("balance", &[], balance),
        module("rares", &["balance"], rares),
        module("rebalance", &[], rebalance),
        module("polish", &[], polish),
        module("purge", &[], purge),
        module("additions", &["rares"], additions),
    ]
}

fn without_id(mut v: Value) -> Value {
    if let Some(o) = v.as_object_mut() {
        o.remove("id");
    }
    v
}

/// One composition of [`mods`] onto a pack, with provenance on or off.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Run {
    /// Paths in the write ledger (0 with provenance off).
    pub ledger_paths: usize,
    /// Conflicts recorded (history-derived ones included).
    pub conflicts: usize,
    /// Nanoseconds spent composing.
    pub nanos: u128,
}

/// The workload's load order and dependency reach, computed once so a
/// measurement covers composition alone.
///
/// # Panics
///
/// If the fixed workload's dependencies do not order.
#[must_use]
pub fn order(mods: &[ModInput]) -> (Vec<usize>, Vec<Vec<bool>>) {
    load_order(mods).expect("workload mods order")
}

/// Composes the workload onto `pack` in place. Callers clone the base
/// first, outside whatever they measure (allocations, time).
///
/// # Panics
///
/// If the fixed workload fails to apply.
#[must_use]
pub fn apply(
    spec: &PackSpec,
    pack: &mut Pack,
    mods: &[ModInput],
    order: &(Vec<usize>, Vec<Vec<bool>>),
    provenance: bool,
) -> Run {
    let caps = BTreeSet::new();
    let mut history = History::default();
    let mut conflicts = Vec::with_capacity(64);
    let start = Instant::now();
    let ledger_paths = if provenance {
        let mut ledger = Ledger::new(order.1.clone());
        apply_mods(
            spec,
            pack,
            mods,
            &order.0,
            &caps,
            &mut ledger,
            &mut history,
            &mut conflicts,
        )
        .expect("workload applies");
        conflicts.append(&mut ledger.conflicts);
        ledger.paths()
    } else {
        apply_mods(
            spec,
            pack,
            mods,
            &order.0,
            &caps,
            &mut Off,
            &mut history,
            &mut conflicts,
        )
        .expect("workload applies");
        0
    };
    Run {
        ledger_paths,
        conflicts: conflicts.len(),
        nanos: start.elapsed().as_nanos(),
    }
}
