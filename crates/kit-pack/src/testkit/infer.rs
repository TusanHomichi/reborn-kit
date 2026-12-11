//! Schema inference from sample data, for differential tests on real packs
//! whose game types this crate does not link.
//!
//! Inference is a test tool, not part of the kit's contract: a real game
//! declares its spec. The rules are deliberately simple — arrays of records
//! with a unique key field become keyed tables, objects with a string tag
//! whose variants differ become tagged unions, arrays of integer rows become
//! grids, and anything mixed becomes opaque.

use crate::key::{AtomTy, KeyTy};
use crate::num::{FloatPolicy, FloatWidth, SAFE_INT};
use crate::ty::{Access, Encoding, FieldDef, Order, Rows, StructTy, TableSpec, Ty, UnionTy};
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};

/// Record fields tried, in order, as a keyed array's key.
pub const KEY_FIELDS: &[&str] = &["id", "index", "key", "slot", "name"];
/// Fields tried, in order, as a tagged union's tag.
pub const TAG_FIELDS: &[&str] = &["kind", "shape", "type"];
/// Longest inferred string key.
pub const KEY_MAX_LEN: u8 = 64;
const KEY_DIGITS: u8 = 15;
const GRID_DIM: u32 = 1 << 20;

/// Whether a JSON tree holds any non-integer number.
#[must_use]
pub fn has_float(v: &Value) -> bool {
    match v {
        Value::Number(n) => n.as_i64().is_none() && n.as_u64().is_none(),
        Value::Array(a) => a.iter().any(has_float),
        Value::Object(o) => o.values().any(has_float),
        _ => false,
    }
}

/// The number policy inference picks for a document: integer-strict unless
/// it holds floats.
#[must_use]
pub fn policy_for(samples: &[&Value]) -> FloatPolicy {
    if samples.iter().any(|v| has_float(v)) {
        FloatPolicy::Allow {
            width: FloatWidth::F64,
        }
    } else {
        FloatPolicy::Disallow
    }
}

/// Infers one type covering every sample.
#[must_use]
pub fn infer(samples: &[&Value], floats: FloatPolicy) -> Ty {
    let present: Vec<&Value> = samples.iter().copied().filter(|v| !v.is_null()).collect();
    if present.is_empty() {
        return Ty::Any;
    }
    let ty = infer_present(&present, floats);
    if present.len() < samples.len() && ty != Ty::Any {
        Ty::Nullable(Box::new(ty))
    } else {
        ty
    }
}

fn infer_present(samples: &[&Value], floats: FloatPolicy) -> Ty {
    if samples.iter().all(|v| v.is_boolean()) {
        return Ty::Bool;
    }
    if samples.iter().all(|v| v.is_number()) {
        let ints = samples.iter().all(|v| {
            v.as_i64()
                .is_some_and(|i| (-SAFE_INT..=SAFE_INT).contains(&i))
        });
        if ints {
            return Ty::Int {
                min: -SAFE_INT,
                max: SAFE_INT,
            };
        }
        if floats.allows_floats()
            && samples
                .iter()
                .all(|v| v.as_u64().is_none_or(|u| u < (1 << 53)))
        {
            return Ty::Float {
                min: -f64::MAX,
                max: f64::MAX,
            };
        }
        return Ty::Any;
    }
    if samples.iter().all(|v| v.is_string()) {
        return Ty::Str {
            max_chars: u32::MAX,
            charset: None,
        };
    }
    if samples.iter().all(|v| v.is_array()) {
        let arrays: Vec<&Vec<Value>> = samples.iter().filter_map(|v| v.as_array()).collect();
        return infer_array(&arrays, floats);
    }
    if samples.iter().all(|v| v.is_object()) {
        return infer_object(samples, floats);
    }
    Ty::Any
}

fn key_atom(values: &[&Value]) -> Option<AtomTy> {
    if values.iter().all(|v| {
        v.as_i64()
            .is_some_and(|i| (0..10_i64.pow(u32::from(KEY_DIGITS))).contains(&i))
    }) {
        return Some(AtomTy::Int { digits: KEY_DIGITS });
    }
    let strings: Option<Vec<&str>> = values.iter().map(|v| v.as_str()).collect();
    text_atom(&strings?)
}

/// The narrowest string grammar every key in `keys` fits: identifiers, or
/// else printable text.
fn text_atom(keys: &[&str]) -> Option<AtomTy> {
    if keys.iter().all(|s| AtomTy::str_ok(s, KEY_MAX_LEN)) {
        return Some(AtomTy::Str {
            max_len: KEY_MAX_LEN,
        });
    }
    keys.iter()
        .all(|s| AtomTy::text_ok(s, KEY_MAX_LEN))
        .then_some(AtomTy::Text {
            max_len: KEY_MAX_LEN,
        })
}

fn infer_table(arrays: &[&Vec<Value>], floats: FloatPolicy) -> Option<Ty> {
    let records: Vec<&serde_json::Map<String, Value>> = arrays
        .iter()
        .flat_map(|a| a.iter())
        .map(Value::as_object)
        .collect::<Option<_>>()?;
    if records.is_empty() {
        return None;
    }
    for field in KEY_FIELDS {
        let values: Option<Vec<&Value>> = records.iter().map(|r| r.get(*field)).collect();
        let Some(values) = values else { continue };
        let Some(atom) = key_atom(&values) else {
            continue;
        };
        let unique = arrays.iter().all(|a| {
            let keys: BTreeSet<String> = a
                .iter()
                .filter_map(|r| r.get(*field))
                .map(Value::to_string)
                .collect();
            keys.len() == a.len()
        });
        if !unique {
            continue;
        }
        let dense = matches!(atom, AtomTy::Int { .. })
            && arrays.iter().all(|a| {
                a.iter()
                    .enumerate()
                    .all(|(i, r)| r.get(*field).and_then(Value::as_u64) == u64::try_from(i).ok())
            });
        let stripped: Vec<Value> = records
            .iter()
            .map(|r| {
                let mut r = (*r).clone();
                r.remove(*field);
                Value::Object(r)
            })
            .collect();
        let refs: Vec<&Value> = stripped.iter().collect();
        let row = infer_object(&refs, floats);
        return Some(Ty::Table(Box::new(TableSpec {
            name: None,
            key: KeyTy(vec![atom]),
            encoding: Encoding::KeyedArray {
                key_fields: vec![(*field).to_owned()],
                order: if dense { Order::Dense } else { Order::Stable },
            },
            rows: Rows::Uniform(row),
            add: true,
            delete: true,
            min_rows: 0,
            max_rows: None,
        })));
    }
    None
}

fn infer_array(arrays: &[&Vec<Value>], floats: FloatPolicy) -> Ty {
    if let Some(table) = infer_table(arrays, floats) {
        return table;
    }
    let elems: Vec<&Value> = arrays.iter().flat_map(|a| a.iter()).collect();
    let int_rows = !elems.is_empty()
        && elems.iter().all(|e| {
            e.as_array().is_some_and(|row| {
                row.iter().all(|c| {
                    c.as_i64()
                        .is_some_and(|i| (-SAFE_INT..=SAFE_INT).contains(&i))
                })
            })
        });
    if int_rows {
        return Ty::Grid {
            cell: Box::new(Ty::Int {
                min: -SAFE_INT,
                max: SAFE_INT,
            }),
            max_dim: GRID_DIM,
        };
    }
    Ty::List {
        item: Box::new(infer(&elems, floats)),
        max_items: u32::MAX,
    }
}

fn infer_struct(objs: &[&Value], floats: FloatPolicy, skip: Option<&str>) -> Option<StructTy> {
    let mut by_field: BTreeMap<&str, Vec<&Value>> = BTreeMap::new();
    for o in objs {
        for (k, v) in o.as_object()? {
            if Some(k.as_str()) != skip {
                by_field.entry(k).or_default().push(v);
            }
        }
    }
    if by_field.keys().any(|k| k.is_empty() || k.starts_with('$')) {
        return None;
    }
    let fields = by_field
        .into_iter()
        .map(|(name, values)| {
            let required = values.len() == objs.len();
            let def = FieldDef {
                ty: infer(&values, floats),
                required,
                access: Access::Write,
                default: None,
            };
            (name.to_owned(), def)
        })
        .collect();
    Some(StructTy { fields })
}

fn infer_union(objs: &[&Value], floats: FloatPolicy) -> Option<Ty> {
    for tag in TAG_FIELDS {
        let mut groups: BTreeMap<&str, Vec<&Value>> = BTreeMap::new();
        for o in objs {
            let name = o.get(*tag)?.as_str()?;
            groups.entry(name).or_default().push(o);
        }
        if groups.len() < 2 {
            continue;
        }
        let shapes: BTreeSet<BTreeSet<&String>> = groups
            .values()
            .map(|g| {
                g.iter()
                    .filter_map(|o| o.as_object())
                    .flat_map(|o| o.keys())
                    .collect()
            })
            .collect();
        if shapes.len() < 2 {
            continue;
        }
        let mut variants = BTreeMap::new();
        for (name, group) in &groups {
            variants.insert((*name).to_owned(), infer_struct(group, floats, Some(tag))?);
        }
        if let Some(u) = unify_variants(tag, variants) {
            return Some(Ty::Union(u));
        }
    }
    None
}

fn unify_variants(tag: &str, mut variants: BTreeMap<String, StructTy>) -> Option<UnionTy> {
    let mut shared: BTreeMap<String, FieldDef> = BTreeMap::new();
    for v in variants.values() {
        for (name, f) in &v.fields {
            match shared.get_mut(name) {
                Some(seen) if seen.ty != f.ty => return None,
                Some(seen) => seen.required &= f.required,
                None => {
                    shared.insert(name.clone(), f.clone());
                }
            }
        }
    }
    let counts: BTreeMap<&String, usize> = shared
        .keys()
        .map(|n| {
            (
                n,
                variants
                    .values()
                    .filter(|v| v.fields.contains_key(n))
                    .count(),
            )
        })
        .collect();
    for v in variants.values_mut() {
        for (name, f) in &mut v.fields {
            if counts[name] > 1 {
                f.required = shared[name].required;
            }
        }
    }
    Some(UnionTy {
        kind_field: tag.to_owned(),
        variants,
    })
}

fn infer_object(objs: &[&Value], floats: FloatPolicy) -> Ty {
    if let Some(u) = infer_union(objs, floats) {
        return u;
    }
    infer_struct(objs, floats, None).map_or(Ty::Any, Ty::Struct)
}

/// A map-object table whose rows are inferred from `values` (for documents a
/// game declares as `{id: record}` maps).
#[must_use]
pub fn infer_map_table(values: &[&Value], floats: FloatPolicy) -> Ty {
    let rows: Vec<&Value> = values
        .iter()
        .filter_map(|v| v.as_object())
        .flat_map(|o| o.values())
        .collect();
    let names: Vec<&str> = values
        .iter()
        .filter_map(|v| v.as_object())
        .flat_map(|o| o.keys().map(String::as_str))
        .collect();
    let key = text_atom(&names).map_or_else(|| KeyTy::str(KEY_MAX_LEN), |a| KeyTy(vec![a]));
    Ty::Table(Box::new(TableSpec {
        name: None,
        key,
        encoding: Encoding::MapObject,
        rows: Rows::Uniform(infer(&rows, floats)),
        add: true,
        delete: true,
        min_rows: 0,
        max_rows: None,
    }))
}
