//! Draft 2020-12 JSON Schemas for patches, `mod.json` and pack ids,
//! generated from the same type model and rules the parser uses, so editors
//! and the engine cannot drift apart.
//!
//! The patch schema accepts exactly what [`crate::patch::parse`] accepts,
//! except for the static rules JSON Schema cannot express (see
//! [`crate::error::ErrorClass::ShapeGap`]); there the schema is looser and
//! the parser is the authority. [`ContentSpec::patch_schema`] adds the
//! shorthand keys of the codecs bound in a content spec at their sites.

use crate::content::{Binding, ContentSpec, Here, Sites, by_field, into_rows, records};
use crate::key::KeyTy;
use crate::manifest::{
    GameExt, ID_MAX_LEN, ID_PUNCTUATION, PackKind, SUPPORTED_SCHEMA_VERSIONS, WINDOWS_RESERVED,
};
use crate::num::FloatPolicy;
use crate::ty::{
    Charset, DocSpec, Encoding, Extras, FieldDef, Layout, Rows, StructTy, TableSpec, Ty, UnionTy,
};
use serde_json::{Map, Value, json};
use std::collections::BTreeSet;

pub use crate::schema_set::{SchemaCheckIssue, SchemaSet, SchemaSetError, render_schema};

/// The meta-schema URI every generated schema declares.
pub const DRAFT_2020_12: &str = "https://json-schema.org/draft/2020-12/schema";

struct S<'a> {
    floats: FloatPolicy,
    caps: &'a BTreeSet<String>,
    /// Base data: every field may appear, whatever its access.
    base: bool,
    /// Base data that keeps undeclared fields ([`Extras::KeepFromRoot`]).
    extras: bool,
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
            Ty::Str { max_chars, charset } => {
                let mut s = json!({"type": "string", "maxLength": max_chars});
                if let Some(c) = charset {
                    s["pattern"] = Value::String(charset_pattern(c));
                }
                s
            }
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
        let mut out = obj(props, required);
        if self.extras {
            // Any other member, as an opaque value, under a name that is
            // not a directive.
            out["additionalProperties"] = json!({"$ref": "#/$defs/any"});
            out["propertyNames"] = json!({"not": {"pattern": "^\\$"}});
        }
        out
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

    fn field(&self, f: &FieldDef, here: &[Here<'_>]) -> Value {
        let p = self.patch(&f.ty, here);
        if f.required {
            p
        } else {
            any_of(vec![p, directive("$unset", json!({"const": true}))])
        }
    }

    /// A sparse struct patch; `here` are the codec bindings on their way
    /// through this struct (those whose records it is add their keys).
    fn sparse(&self, st: &StructTy, here: &[Here<'_>]) -> Value {
        let mut fields = by_field(here);
        let mut props: Map<String, Value> = st
            .fields
            .iter()
            .filter(|(_, f)| self.writable(f))
            .map(|(n, f)| {
                let sub = fields.remove(n.as_str()).unwrap_or_default();
                (n.clone(), self.field(f, &sub))
            })
            .collect();
        let mut exclusive = Map::new();
        let mut constraints = Vec::new();
        for binding in records(here) {
            let codec = binding.codec.as_ref();
            props.extend(
                codec
                    .patch_key_schemas()
                    .into_iter()
                    .map(|(k, v)| (k.to_owned(), v)),
            );
            // A shorthand key beside a field its codec writes is a
            // shorthand conflict.
            let written: Map<String, Value> = codec
                .writes()
                .iter()
                .map(|w| ((*w).to_owned(), json!(false)))
                .collect();
            for k in codec.keys() {
                exclusive.insert((*k).to_owned(), json!({ "properties": written }));
            }
            constraints.extend(codec.patch_constraints());
        }
        let mut out = obj(props, Vec::new());
        if !exclusive.is_empty() {
            out["dependentSchemas"] = Value::Object(exclusive);
        }
        if !constraints.is_empty() {
            out["allOf"] = Value::Array(constraints);
        }
        out
    }

    /// Schema of a patch; `here` are the codec bindings on their way
    /// through this value (empty outside a content spec's sites).
    fn patch(&self, ty: &Ty, here: &[Here<'_>]) -> Value {
        match ty {
            Ty::Nullable(inner) => any_of(vec![json!({"type": "null"}), self.patch(inner, here)]),
            Ty::Struct(st) => any_of(vec![
                self.sparse(st, here),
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
                branches.extend(u.variants.values().map(|v| self.sparse(v, &[])));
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
                self.table_patch(t, here),
                directive("$replace", self.complete(ty)),
            ]),
            _ => self.complete(ty),
        }
    }

    fn table_patch(&self, t: &TableSpec, here: &[Here<'_>]) -> Value {
        let mut props = Map::new();
        let mut out = json!({"type": "object", "additionalProperties": false});
        match &t.rows {
            Rows::Uniform(row) => {
                let sub = into_rows(here);
                out["patternProperties"] = json!({ t.key.name_pattern(): self.patch(row, &sub) });
                if t.add {
                    // A row added with a shorthand its codec expands
                    // without a base; rows carry no key fields here, in
                    // any encoding.
                    let mut rows = vec![self.complete(row)];
                    rows.extend(records(&sub).filter_map(|b| b.codec.add_row_schema()));
                    let added = match rows.len() {
                        1 => rows.remove(0),
                        _ => any_of(rows),
                    };
                    props.insert(
                        "$add".into(),
                        json!({
                            "type": "object", "minProperties": 1, "additionalProperties": false,
                            "patternProperties": { t.key.name_pattern(): added }
                        }),
                    );
                }
            }
            Rows::BySlot(classes) => {
                for c in classes {
                    for slot in c.first..=c.last {
                        props.insert(slot.to_string(), self.patch(&c.row, &[]));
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

/// Schema of one patch file of `doc`, for a mod holding `caps`. Shorthand
/// keys are not part of it: see [`ContentSpec::patch_schema`].
#[must_use]
pub fn patch_schema(doc: &DocSpec, caps: &BTreeSet<String>) -> Value {
    patch_schema_with(doc, caps, &[])
}

/// [`patch_schema`] with the shorthand keys of `bindings` (codecs bound to
/// `doc`) at their sites.
pub(crate) fn patch_schema_with(
    doc: &DocSpec,
    caps: &BTreeSet<String>,
    bindings: &[&Binding],
) -> Value {
    let s = S {
        floats: doc.floats,
        caps,
        base: false,
        extras: false,
    };
    let sites = Sites::new(bindings.iter().copied());
    let here = sites.root();
    let body = match (doc.layout, &doc.root) {
        (Layout::Dir, Ty::Table(t)) => s.table_patch(t, &here),
        (_, root) => s.patch(root, &here),
    };
    wrap(&s, body)
}

impl ContentSpec {
    /// Schema of one patch file of spec document `doc` (a family's name
    /// for its members), for a mod holding `caps`: [`patch_schema`] with
    /// the keys of the codecs bound to it at their sites. A shorthand
    /// key beside a field its codec writes is refused, and so is one in a
    /// complete value, except an `$add` row of a codec that offers
    /// [`ShorthandCodec::add_row_schema`](crate::codec::ShorthandCodec::add_row_schema).
    /// `None` for a name the spec does not declare.
    #[must_use]
    pub fn patch_schema(&self, doc: &str, caps: &BTreeSet<String>) -> Option<Value> {
        let spec = self.pack.docs.get(doc)?;
        let bindings: Vec<&Binding> = self.bindings(doc).collect();
        Some(patch_schema_with(spec, caps, &bindings))
    }
}

/// Schema of `doc`'s base wire form (one file of it, for merged directories).
/// A document that keeps root extras ([`Extras::KeepFromRoot`]) accepts any
/// other member of a struct or union value whose name does not start with
/// `$`; patch schemas never do.
#[must_use]
pub fn value_schema(doc: &DocSpec) -> Value {
    let all = BTreeSet::new();
    let s = S {
        floats: doc.floats,
        caps: &all,
        base: true,
        extras: doc.extras == Extras::KeepFromRoot,
    };
    wrap(&s, s.complete(&doc.root))
}

/// A pack id, as [`PackId::new`](crate::manifest::PackId::new) accepts it.
#[must_use]
pub fn pack_id_schema() -> Value {
    let punctuation: String = ID_PUNCTUATION
        .iter()
        .map(|&b| {
            let c = char::from(b);
            if "]\\^-".contains(c) {
                format!("\\{c}")
            } else {
                c.to_string()
            }
        })
        .collect();
    json!({
        "type": "string",
        "pattern": format!("^[a-z0-9][a-z0-9{punctuation}]{{0,{}}}$", ID_MAX_LEN - 1),
        "not": {"pattern": format!("^({})(\\.|$)", WINDOWS_RESERVED.join("|"))},
    })
}

/// One saved mod-list entry ([`crate::resolver::ModEntry`]).
#[must_use]
pub fn mod_entry_schema() -> Value {
    let mut props = Map::new();
    props.insert("id".into(), pack_id_schema());
    props.insert("enabled".into(), json!({"type": "boolean"}));
    obj(props, vec!["id".into(), "enabled".into()])
}

/// A SemVer 2.0 version (the grammar's own expression); looser than the
/// parser only for numbers past 64 bits.
const SEMVER: &str = r"^(0|[1-9]\d*)\.(0|[1-9]\d*)\.(0|[1-9]\d*)(?:-((?:0|[1-9]\d*|\d*[a-zA-Z-][0-9a-zA-Z-]*)(?:\.(?:0|[1-9]\d*|\d*[a-zA-Z-][0-9a-zA-Z-]*))*))?(?:\+([0-9a-zA-Z-]+(?:\.[0-9a-zA-Z-]+)*))?$";

/// `mod.json` for a game whose extension is `Ext`: what
/// [`PackManifest::from_node`](crate::manifest::PackManifest::from_node)
/// reads. Version ranges are text the parser checks; the extension block is
/// [`GameExt::schema`].
#[must_use]
pub fn manifest_schema<Ext: GameExt>() -> Value {
    let id = pack_id_schema();
    // Not `uniqueItems`: the decoder reads these lists as sets, so a
    // repeated id is accepted, and the schema must not refuse a file the
    // parser reads.
    let ids = json!({"type": "array", "items": id});
    let reqs =
        json!({"type": "object", "propertyNames": id, "additionalProperties": {"type": "string"}});
    let strings = json!({"type": "array", "items": {"type": "string"}});
    let mut game = Map::new();
    game.insert(Ext::NAMESPACE.to_owned(), Ext::schema());
    let kinds = [
        PackKind::Base,
        PackKind::Sandbox,
        PackKind::TotalConversion,
        PackKind::Overlay,
    ]
    .map(PackKind::as_str);
    let mut props = Map::new();
    props.insert(
        "schema_version".into(),
        json!({
            "type": "integer",
            "minimum": SUPPORTED_SCHEMA_VERSIONS.start(),
            "maximum": SUPPORTED_SCHEMA_VERSIONS.end(),
        }),
    );
    props.insert("id".into(), id.clone());
    props.insert("name".into(), json!({"type": "string"}));
    props.insert(
        "version".into(),
        json!({"type": "string", "pattern": SEMVER}),
    );
    props.insert("kind".into(), json!({"enum": kinds}));
    props.insert("authors".into(), strings.clone());
    props.insert("description".into(), json!({"type": ["string", "null"]}));
    props.insert("capabilities".into(), strings);
    props.insert("requires".into(), reqs.clone());
    props.insert("load_after".into(), ids.clone());
    props.insert("load_before".into(), ids);
    props.insert("conflicts".into(), reqs);
    props.insert("game".into(), obj(game, Vec::new()));
    let mut schema = obj(
        props,
        ["schema_version", "id", "name", "version", "kind"]
            .map(String::from)
            .to_vec(),
    );
    schema["$schema"] = json!(DRAFT_2020_12);
    schema
}

/// The anchored pattern accepting exactly the strings of `charset`'s
/// characters: one class of its ranges, every character a class treats
/// specially escaped (`\`, `]`, `[`, `^`, `-`) so that a regex engine
/// reading character classes the common way reads it as written; the
/// tests check it with the Rust `jsonschema` crate.
#[must_use]
pub fn charset_pattern(charset: &Charset) -> String {
    fn put(out: &mut String, c: char) {
        if matches!(c, '\\' | ']' | '[' | '^' | '-') {
            out.push('\\');
        }
        out.push(c);
    }
    let mut out = String::from("^[");
    for &(lo, hi) in charset.as_ranges() {
        put(&mut out, lo);
        if hi != lo {
            out.push('-');
            put(&mut out, hi);
        }
    }
    out.push_str("]*$");
    out
}
