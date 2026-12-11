//! Draft 2020-12 JSON Schemas for patches, generated from the same type
//! model the parser uses, so editors and the engine cannot drift apart.
//!
//! The patch schema accepts exactly what [`crate::patch::parse`] accepts,
//! except for the static rules JSON Schema cannot express (see
//! [`crate::error::ErrorClass::ShapeGap`]); there the schema is looser and
//! the parser is the authority.

use crate::key::KeyTy;
use crate::num::FloatPolicy;
use crate::ty::{DocSpec, Encoding, FieldDef, Layout, Rows, StructTy, TableSpec, Ty, UnionTy};
use serde_json::{Map, Value, json};
use std::collections::BTreeSet;

/// The meta-schema URI every generated schema declares.
pub const DRAFT_2020_12: &str = "https://json-schema.org/draft/2020-12/schema";

struct S<'a> {
    floats: FloatPolicy,
    caps: &'a BTreeSet<String>,
    /// Base data: every field may appear, whatever its access.
    base: bool,
}

fn obj(props: Map<String, Value>, required: Vec<String>) -> Value {
    let mut o = json!({"type": "object", "properties": props, "additionalProperties": false});
    if !required.is_empty() {
        o["required"] = json!(required);
    }
    o
}

fn directive(name: &str, schema: Value) -> Value {
    let mut props = Map::new();
    props.insert(name.to_owned(), schema);
    obj(props, vec![name.to_owned()])
}

fn any_of(branches: Vec<Value>) -> Value {
    json!({ "anyOf": branches })
}

impl S<'_> {
    fn writable(&self, f: &FieldDef) -> bool {
        self.base || f.writable(self.caps)
    }

    /// Schema of a complete value written by a patch.
    fn complete(&self, ty: &Ty) -> Value {
        match ty {
            Ty::Bool => json!({"type": "boolean"}),
            Ty::Int { min, max } => json!({"type": "integer", "minimum": min, "maximum": max}),
            Ty::Float { min, max } => json!({"type": "number", "minimum": min, "maximum": max}),
            Ty::Str { max_chars } => json!({"type": "string", "maxLength": max_chars}),
            Ty::Enum(vs) => json!({ "enum": vs }),
            Ty::Ladder(steps) => json!({ "enum": steps }),
            Ty::Ref { key, .. } => key.value_schema(),
            Ty::Nullable(inner) => any_of(vec![json!({"type": "null"}), self.complete(inner)]),
            Ty::Struct(st) => self.complete_struct(st, None),
            Ty::Union(u) => self.complete_union(u),
            Ty::List { item, max_items } => {
                json!({"type": "array", "items": self.complete(item), "maxItems": max_items})
            }
            Ty::Set(item) => {
                json!({"type": "array", "items": self.complete(item), "uniqueItems": true})
            }
            Ty::Grid { cell, max_dim } => json!({
                "type": "array", "maxItems": max_dim,
                "items": {"type": "array", "maxItems": max_dim, "items": self.complete(cell)}
            }),
            Ty::Table(t) => self.table_wire(t),
            Ty::Any => json!({"$ref": "#/$defs/any"}),
        }
    }

    fn complete_struct(&self, st: &StructTy, tag: Option<(&str, &str)>) -> Value {
        let mut props = Map::new();
        let mut required = Vec::new();
        if let Some((tag, variant)) = tag {
            props.insert(tag.to_owned(), json!({ "const": variant }));
            required.push(tag.to_owned());
        }
        for (name, f) in &st.fields {
            if !self.writable(f) {
                continue;
            }
            let mut field = self.complete(&f.ty);
            match (&f.default, self.base) {
                // A complete value written by a patch may omit a field with
                // a declared default; the parser fills it in.
                (Some(default), false) => {
                    if let Value::Object(o) = &mut field {
                        o.insert("default".to_owned(), default.clone());
                    }
                }
                _ if f.required => required.push(name.clone()),
                _ => {}
            }
            props.insert(name.clone(), field);
        }
        obj(props, required)
    }

    fn complete_union(&self, u: &UnionTy) -> Value {
        any_of(
            u.variants
                .iter()
                .map(|(name, v)| self.complete_struct(v, Some((&u.kind_field, name))))
                .collect(),
        )
    }

    fn row_schema(&self, t: &TableSpec, ty: &Ty, key_fields: &[String]) -> Value {
        let mut row = self.complete(ty);
        if key_fields.is_empty() {
            return row;
        }
        let add_keys = |o: &mut Value| {
            if let Some(props) = o.get_mut("properties").and_then(Value::as_object_mut) {
                for (field, atom) in key_fields.iter().zip(&t.key.0) {
                    props.insert(field.clone(), KeyTy(vec![atom.clone()]).value_schema());
                }
            }
            if let Some(req) = o.get_mut("required").and_then(Value::as_array_mut) {
                req.extend(key_fields.iter().map(|f| json!(f)));
            } else {
                o["required"] = json!(key_fields);
            }
        };
        if let Some(branches) = row.get_mut("anyOf").and_then(Value::as_array_mut) {
            branches.iter_mut().for_each(add_keys);
        } else {
            add_keys(&mut row);
        }
        row
    }

    fn table_wire(&self, t: &TableSpec) -> Value {
        match (&t.encoding, &t.rows) {
            (Encoding::KeyedArray { key_fields, .. }, Rows::Uniform(ty)) => {
                let mut arr = json!({"type": "array", "items": self.row_schema(t, ty, key_fields)});
                if key_fields.is_empty() {
                    arr["maxItems"] = json!(t.key.0[0].max_int() + 1);
                }
                arr
            }
            (Encoding::KeyedArray { key_fields, .. }, Rows::BySlot(classes)) => {
                let mut items = Vec::new();
                for c in classes {
                    for _ in c.first..=c.last {
                        items.push(self.row_schema(t, &c.row, key_fields));
                    }
                }
                json!({"type": "array", "prefixItems": items, "items": false})
            }
            (Encoding::MapObject, Rows::Uniform(ty)) => json!({
                "type": "object",
                "patternProperties": { t.key.name_pattern(): self.complete(ty) },
                "additionalProperties": false
            }),
            (Encoding::MapObject, Rows::BySlot(_)) => json!(false),
        }
    }

    fn field(&self, f: &FieldDef) -> Value {
        let p = self.patch(&f.ty);
        if f.required {
            p
        } else {
            any_of(vec![p, directive("$unset", json!({"const": true}))])
        }
    }

    fn sparse(&self, st: &StructTy) -> Value {
        let props = st
            .fields
            .iter()
            .filter(|(_, f)| self.writable(f))
            .map(|(n, f)| (n.clone(), self.field(f)))
            .collect();
        obj(props, Vec::new())
    }

    /// Schema of a patch.
    fn patch(&self, ty: &Ty) -> Value {
        match ty {
            Ty::Nullable(inner) => any_of(vec![json!({"type": "null"}), self.patch(inner)]),
            Ty::Struct(st) => any_of(vec![
                self.sparse(st),
                directive("$replace", self.complete(ty)),
            ]),
            Ty::Union(u) => {
                let mut branches = vec![directive("$replace", self.complete(ty))];
                if let Some(tagged) = self
                    .complete_union(u)
                    .get("anyOf")
                    .and_then(Value::as_array)
                {
                    branches.extend(tagged.iter().cloned());
                }
                branches.extend(u.variants.values().map(|v| self.sparse(v)));
                any_of(branches)
            }
            Ty::Set(item) => {
                let ops = json!({"type": "array", "minItems": 1, "uniqueItems": true, "items": self.complete(item)});
                let mut props = Map::new();
                props.insert("$add".into(), ops.clone());
                props.insert("$remove".into(), ops);
                let mut edit = obj(props, Vec::new());
                edit["minProperties"] = json!(1);
                any_of(vec![edit, directive("$replace", self.complete(ty))])
            }
            Ty::Grid { cell, max_dim } => {
                let idx =
                    json!({"type": "integer", "minimum": 0, "maximum": i64::from(*max_dim) - 1});
                let entry = json!({
                    "type": "array", "minItems": 3, "maxItems": 3,
                    "prefixItems": [idx, idx, self.complete(cell)]
                });
                let cells = directive(
                    "cells",
                    json!({"type": "array", "minItems": 1, "items": entry}),
                );
                any_of(vec![cells, directive("$replace", self.complete(ty))])
            }
            Ty::Table(t) => any_of(vec![
                self.table_patch(t),
                directive("$replace", self.complete(ty)),
            ]),
            _ => self.complete(ty),
        }
    }

    fn table_patch(&self, t: &TableSpec) -> Value {
        let mut props = Map::new();
        let mut out = json!({"type": "object", "additionalProperties": false});
        match &t.rows {
            Rows::Uniform(row) => {
                out["patternProperties"] = json!({ t.key.name_pattern(): self.patch(row) });
                if t.add {
                    props.insert(
                        "$add".into(),
                        json!({
                            "type": "object", "minProperties": 1, "additionalProperties": false,
                            "patternProperties": { t.key.name_pattern(): self.complete(row) }
                        }),
                    );
                }
            }
            Rows::BySlot(classes) => {
                for c in classes {
                    for slot in c.first..=c.last {
                        props.insert(slot.to_string(), self.patch(&c.row));
                    }
                }
            }
        }
        if t.delete {
            props.insert(
                "$delete".into(),
                json!({"type": "array", "minItems": 1, "uniqueItems": true, "items": t.key.value_schema()}),
            );
        }
        out["properties"] = Value::Object(props);
        out
    }

    fn any_def(&self) -> Value {
        let number = match self.floats {
            FloatPolicy::Disallow => "integer",
            FloatPolicy::Allow { .. } => "number",
        };
        json!({"anyOf": [
            {"type": ["null", "boolean", "string", number]},
            {"type": "array", "items": {"$ref": "#/$defs/any"}},
            {"type": "object", "propertyNames": {"not": {"pattern": "^\\$"}},
             "additionalProperties": {"$ref": "#/$defs/any"}}
        ]})
    }
}

fn wrap(s: &S<'_>, body: Value) -> Value {
    let mut root = json!({ "$schema": DRAFT_2020_12, "$defs": { "any": s.any_def() } });
    if let (Value::Object(r), Value::Object(b)) = (&mut root, body) {
        r.extend(b);
    }
    root
}

/// Schema of one patch file of `doc`, for a mod holding `caps`.
#[must_use]
pub fn patch_schema(doc: &DocSpec, caps: &BTreeSet<String>) -> Value {
    let s = S {
        floats: doc.floats,
        caps,
        base: false,
    };
    let body = match (doc.layout, &doc.root) {
        (Layout::Dir, Ty::Table(t)) => s.table_patch(t),
        (_, root) => s.patch(root),
    };
    wrap(&s, body)
}

/// Schema of `doc`'s base wire form (one file of it, for merged directories).
#[must_use]
pub fn value_schema(doc: &DocSpec) -> Value {
    let all = BTreeSet::new();
    let s = S {
        floats: doc.floats,
        caps: &all,
        base: true,
    };
    wrap(&s, s.complete(&doc.root))
}
