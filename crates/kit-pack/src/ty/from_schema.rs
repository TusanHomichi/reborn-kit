//! Derive a [`Ty`] (and [`FloatPolicy`]) from a Draft 2020-12 JSON Schema
//! value, and merge multiple derived views of one document with [`union_ty`].
//!
//! Operating on [`serde_json::Value`] keeps `kit-pack` independent of any
//! schema generator crate: a game generates a Draft 2020-12 schema from its
//! serde types (for example with `schemars`) and passes the root JSON value
//! here.
//!
//! Conversion by JSON Schema construct:
//!
//! - object with `properties` (optionally combined with a `#/$defs/…` `$ref`
//!   chain with non-overlapping properties) and no open
//!   `additionalProperties`/`patternProperties`: [`Ty::Struct`] (required as
//!   the schema declares);
//! - object with open `additionalProperties` or `patternProperties`: [`Ty::Any`]
//!   (written whole unless promoted to a table);
//! - `"integer"`: [`Ty::Int`] within `minimum`/`maximum`/`exclusiveMinimum`/
//!   `exclusiveMaximum` (else its `format`), intersected with `±SAFE_INT`;
//! - `"number"`: under [`SchemaFloats::Allow`], [`Ty::Float`] (`F32` for
//!   `"format": "float"`, widening to `F64` if any non-`float` number is seen);
//!   under [`SchemaFloats::Disallow`], [`Ty::Any`] with the site recorded in
//!   [`DerivedTy::float_paths`];
//! - string `const`, string `enum`, or `anyOf`/`oneOf` of single string
//!   constants/enums: [`Ty::Enum`];
//! - `anyOf`/`oneOf` of two branches where one is `{ "type": "null" }`, or
//!   `type: [T, "null"]`: [`Ty::Nullable`] (flattened so nested nullables never
//!   violate [`validate_spec`](super::validate_spec));
//! - `anyOf`/`oneOf` of objects sharing one required constant string tag field
//!   with agreeing shared fields: [`Ty::Union`];
//! - single-element `allOf` without sibling structural/type constraints:
//!   unwrapped to its element;
//! - `"array"` with `items` and no `prefixItems`: [`Ty::List`];
//! - anything else (untagged/externally tagged enums, tuples, multi-clause
//!   `allOf`, recursive `$ref`s, empty enums, `$`-prefixed property names, or
//!   objects marked with [`SchemaDeriveOptions::opaque_marker`]): [`Ty::Any`].
//!
//! Float discovery runs as an independent, exhaustive pass over every
//! reachable subschema (`allOf`, `anyOf`, `oneOf`, `$ref`, `type`, literals,
//! arrays, and objects) so [`DerivedTy::floats`] and [`DerivedTy::float_paths`]
//! stay sound for [`wire::decode`](crate::wire::decode) even when a construct
//! falls back to [`Ty::Any`].

use super::{FieldDef, StructTy, Ty, UnionTy};
use crate::num::{FloatPolicy, FloatWidth, SAFE_INT};
use serde_json::{Map, Value};
use std::collections::{BTreeMap, BTreeSet};
use std::fmt;

/// How [`ty_from_schema`] treats JSON Schema `"number"` nodes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum SchemaFloats {
    /// Allow floats: emit [`Ty::Float`] and track the document's widest
    /// [`FloatWidth`] (`F32` when every float has `"format": "float"`, else
    /// `F64`).
    #[default]
    Allow,
    /// Disallow floats: keep [`DerivedTy::floats`] as [`FloatPolicy::Disallow`],
    /// substitute [`Ty::Any`] at `"number"` sites, and record every offending
    /// path in [`DerivedTy::float_paths`].
    Disallow,
}

/// Options controlling [`ty_from_schema`].
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct SchemaDeriveOptions<'a> {
    /// How `"number"` schemas are handled.
    pub floats: SchemaFloats,
    /// Optional boolean extension keyword (for example `"x-game-opaque"`). Any
    /// schema object with `<marker>: true` derives to [`Ty::Any`].
    pub opaque_marker: Option<&'a str>,
}

impl<'a> SchemaDeriveOptions<'a> {
    /// Default options: floats allowed, no opaque marker.
    #[must_use]
    pub const fn new() -> Self {
        Self {
            floats: SchemaFloats::Allow,
            opaque_marker: None,
        }
    }

    /// Disallow floats (recording their paths in [`DerivedTy::float_paths`]).
    #[must_use]
    pub const fn disallow_floats(mut self) -> Self {
        self.floats = SchemaFloats::Disallow;
        self
    }

    /// Allow floats (`Ty::Float` with derived [`FloatPolicy`]).
    #[must_use]
    pub const fn allow_floats(mut self) -> Self {
        self.floats = SchemaFloats::Allow;
        self
    }

    /// Treat any schema object carrying `<marker>: true` as [`Ty::Any`].
    #[must_use]
    pub const fn with_opaque_marker(mut self, marker: &'a str) -> Self {
        self.opaque_marker = Some(marker);
        self
    }
}

/// Result of deriving a kit type from a Draft 2020-12 JSON Schema.
#[derive(Debug, Clone, PartialEq)]
pub struct DerivedTy {
    /// The derived kit type.
    pub ty: Ty,
    /// Derived float policy for the document (`Disallow` when no floats were
    /// seen or [`SchemaFloats::Disallow`] was configured; `Allow { width }`
    /// otherwise).
    pub floats: FloatPolicy,
    /// Sorted unique schema paths (`"/field/sub"`, with `"*"` for list/map
    /// elements) where `"number"` or fractional literal nodes were encountered.
    pub float_paths: Vec<String>,
}

impl DerivedTy {
    /// Returns [`Self::ty`] when no float schemas were encountered, or
    /// [`Self::float_paths`] otherwise.
    ///
    /// # Errors
    ///
    /// Returns [`Self::float_paths`] if at least one float schema appeared in
    /// the schema.
    pub fn into_strict_int(self) -> Result<Ty, Vec<String>> {
        if self.float_paths.is_empty() {
            Ok(self.ty)
        } else {
            Err(self.float_paths)
        }
    }
}

/// Error returned by [`union_ty`] when two document views disagree on a field
/// or value type.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TyUnionError {
    /// Struct field path to the disagreement (empty at the root).
    pub path: Vec<String>,
    /// Human-readable description of the incompatibility.
    pub detail: String,
}

impl TyUnionError {
    fn at(mut self, field: String) -> Self {
        self.path.insert(0, field);
        self
    }
}

impl fmt::Display for TyUnionError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        for field in &self.path {
            write!(f, "`{field}`: ")?;
        }
        f.write_str(&self.detail)
    }
}

impl std::error::Error for TyUnionError {}

/// Derives a [`Ty`] and [`FloatPolicy`] from a Draft 2020-12 JSON Schema root
/// value.
#[must_use]
pub fn ty_from_schema(schema: &Value, options: &SchemaDeriveOptions<'_>) -> DerivedTy {
    let empty = Map::new();
    let defs = schema
        .get("$defs")
        .and_then(Value::as_object)
        .unwrap_or(&empty);
    let mut cx = Derive {
        defs,
        options,
        stack: Vec::new(),
    };
    let ty = cx.ty(schema);

    let mut scanner = FloatScanner {
        defs,
        stack: Vec::new(),
        at: Vec::new(),
        float_width: None,
        float_paths: BTreeSet::new(),
    };
    scanner.scan(schema);

    let floats = match (options.floats, scanner.float_width) {
        (SchemaFloats::Allow, Some(width)) => FloatPolicy::Allow { width },
        _ => FloatPolicy::Disallow,
    };
    DerivedTy {
        ty,
        floats,
        float_paths: scanner.float_paths.into_iter().collect(),
    }
}

/// Merges two derived [`Ty`] views of one document when several serde types
/// each read part of it: the union of their fields, required where any reader
/// requires it.
///
/// # Errors
///
/// Returns [`TyUnionError`] when two readers assign incompatible types, access
/// modes, or defaults to the same field or value.
pub fn union_ty(a: Ty, b: Ty) -> Result<Ty, TyUnionError> {
    match (a, b) {
        (Ty::Struct(mut a), Ty::Struct(b)) => {
            for (name, field) in b.fields {
                let merged = match a.fields.remove(&name) {
                    None => field,
                    Some(mut have) => {
                        if have.access != field.access {
                            return Err(TyUnionError {
                                path: vec![name],
                                detail: format!(
                                    "conflicting access {:?} vs {:?}",
                                    have.access, field.access
                                ),
                            });
                        }
                        if have.default != field.default {
                            return Err(TyUnionError {
                                path: vec![name],
                                detail: format!(
                                    "conflicting defaults {:?} vs {:?}",
                                    have.default, field.default
                                ),
                            });
                        }
                        have.required |= field.required;
                        have.ty = union_ty(have.ty, field.ty).map_err(|e| e.at(name.clone()))?;
                        have
                    }
                };
                a.fields.insert(name, merged);
            }
            Ok(Ty::Struct(a))
        }
        (Ty::Nullable(a), Ty::Nullable(b)) => Ok(nullable(union_ty(*a, *b)?)),
        (Ty::Nullable(a), b) | (b, Ty::Nullable(a)) => Ok(nullable(union_ty(*a, b)?)),
        (
            Ty::List {
                item: a,
                max_items: max_a,
            },
            Ty::List {
                item: b,
                max_items: max_b,
            },
        ) => Ok(Ty::List {
            item: Box::new(union_ty(*a, *b)?),
            max_items: max_a.min(max_b),
        }),
        (Ty::Any, other) | (other, Ty::Any) => Ok(other),
        (a, b) if a == b => Ok(a),
        (a, b) => Err(TyUnionError {
            path: Vec::new(),
            detail: format!("read as {a:?} and as {b:?}"),
        }),
    }
}

struct Derive<'a> {
    defs: &'a Map<String, Value>,
    options: &'a SchemaDeriveOptions<'a>,
    /// Definitions currently being visited (a recursive `$ref` becomes `Ty::Any`).
    stack: Vec<String>,
}

impl Derive<'_> {
    fn is_opaque(&self, obj: &Map<String, Value>) -> bool {
        self.options
            .opaque_marker
            .is_some_and(|marker| obj.get(marker) == Some(&Value::Bool(true)))
    }

    fn ty(&mut self, schema: &Value) -> Ty {
        let Some(obj) = schema.as_object() else {
            return Ty::Any;
        };
        if self.is_opaque(obj) {
            return Ty::Any;
        }
        if let Some(Value::Array(parts)) = obj.get("allOf") {
            if let [one] = parts.as_slice()
                && !obj.contains_key("properties")
                && !obj.contains_key("type")
                && !obj.contains_key("$ref")
                && !obj.contains_key("anyOf")
                && !obj.contains_key("oneOf")
                && !is_open_object(obj)
            {
                return self.ty(one);
            }
            return Ty::Any;
        }
        let has_any_of = obj.contains_key("anyOf");
        let has_one_of = obj.contains_key("oneOf");
        if has_any_of || has_one_of {
            if has_any_of && has_one_of
                || obj.contains_key("type")
                || obj.contains_key("properties")
                || obj.contains_key("$ref")
                || is_open_object(obj)
            {
                return Ty::Any;
            }
            let alts = obj.get("anyOf").or_else(|| obj.get("oneOf"));
            return alts
                .and_then(Value::as_array)
                .map_or(Ty::Any, |alts| self.alternatives(alts));
        }
        if let Some(target) = target(obj)
            && !obj.contains_key("properties")
            && !is_open_object(obj)
        {
            return self.with_def(target, |cx, def| cx.ty(def));
        }
        if let Some(c) = obj.get("const") {
            return closed(std::slice::from_ref(c));
        }
        if let Some(Value::Array(values)) = obj.get("enum") {
            return closed(values);
        }
        match obj.get("type") {
            Some(Value::String(t)) => self.typed(t, obj),
            Some(Value::Array(types)) => self.nullable_type(types, obj),
            _ => Ty::Any,
        }
    }

    fn with_def(&mut self, name: &str, f: impl FnOnce(&mut Self, &Value) -> Ty) -> Ty {
        let Some(def) = self.defs.get(name) else {
            return Ty::Any;
        };
        if self.stack.iter().any(|n| n == name) {
            return Ty::Any;
        }
        self.stack.push(name.to_owned());
        let out = f(self, def);
        self.stack.pop();
        out
    }

    fn typed(&mut self, t: &str, obj: &Map<String, Value>) -> Ty {
        match t {
            "boolean" => Ty::Bool,
            "integer" => integer(obj),
            "number" => self.number(obj),
            "string" => Ty::Str {
                max_chars: u32::MAX,
                charset: None,
            },
            "array" => self.list(obj),
            "object" => self.fields(obj).map_or(Ty::Any, Ty::Struct),
            _ => Ty::Any,
        }
    }

    /// `type: [T, "null"]` or `type: ["null", T]`.
    fn nullable_type(&mut self, types: &[Value], obj: &Map<String, Value>) -> Ty {
        let inner: Vec<&Value> = types
            .iter()
            .filter(|t| t.as_str() != Some("null"))
            .collect();
        match inner.as_slice() {
            [Value::String(t)] if types.len() == 2 => nullable(self.typed(t, obj)),
            _ => Ty::Any,
        }
    }

    fn number(&self, obj: &Map<String, Value>) -> Ty {
        if self.options.floats == SchemaFloats::Disallow {
            return Ty::Any;
        }
        let width = float_width_of(obj);
        let limit = match width {
            FloatWidth::F32 => f64::from(f32::MAX),
            FloatWidth::F64 => f64::MAX,
        };
        let min = obj
            .get("minimum")
            .and_then(Value::as_f64)
            .unwrap_or(-limit)
            .clamp(-limit, limit);
        let max = obj
            .get("maximum")
            .and_then(Value::as_f64)
            .unwrap_or(limit)
            .clamp(-limit, limit);
        if !min.is_finite() || !max.is_finite() || min > max {
            return Ty::Any;
        }
        Ty::Float { min, max }
    }

    fn list(&mut self, obj: &Map<String, Value>) -> Ty {
        if obj.contains_key("prefixItems") {
            return Ty::Any;
        }
        let Some(items) = obj.get("items") else {
            return Ty::Any;
        };
        let max_items = obj
            .get("maxItems")
            .and_then(Value::as_u64)
            .and_then(|n| u32::try_from(n).ok())
            .unwrap_or(u32::MAX);
        Ty::List {
            item: Box::new(self.ty(items)),
            max_items,
        }
    }

    /// Collects properties and required names from `obj` and any chained
    /// `#/$defs/…` `$ref`s. Rejects opaque markers, open objects, `$ref`
    /// cycles, and overlapping property definitions across `$ref` hops.
    fn collect_object_chain(
        &self,
        obj: &Map<String, Value>,
        props: &mut Map<String, Value>,
        required: &mut BTreeSet<String>,
        ref_chain: &mut Vec<String>,
    ) -> Option<()> {
        if self.is_opaque(obj)
            || is_open_object(obj)
            || obj.contains_key("allOf")
            || obj.contains_key("anyOf")
            || obj.contains_key("oneOf")
            || obj.contains_key("if")
            || obj.contains_key("then")
            || obj.contains_key("else")
            || obj.contains_key("dependentSchemas")
        {
            return None;
        }
        let has_ref = if let Some(name) = target(obj) {
            if self.stack.iter().any(|n| n == name) || ref_chain.iter().any(|n| n == name) {
                return None;
            }
            let def = self.defs.get(name)?.as_object()?;
            ref_chain.push(name.to_owned());
            self.collect_object_chain(def, props, required, ref_chain)?;
            true
        } else {
            false
        };
        if let Some(p) = obj.get("properties") {
            let p = p.as_object()?;
            if has_ref && p.keys().any(|k| props.contains_key(k)) {
                return None;
            }
            props.extend(p.clone());
        }
        if let Some(r) = obj.get("required") {
            required.extend(
                r.as_array()?
                    .iter()
                    .filter_map(Value::as_str)
                    .map(str::to_owned),
            );
        }
        Some(())
    }

    /// The fields of an object schema (its own and any chained `$ref`'d
    /// structs); `None` for an opaque-marked object, a map/open object,
    /// recursive `$ref`, overlapping `$ref` properties, invalid field name, or
    /// non-struct reference.
    fn fields(&mut self, obj: &Map<String, Value>) -> Option<StructTy> {
        let mut props: Map<String, Value> = Map::new();
        let mut required: BTreeSet<String> = BTreeSet::new();
        let mut ref_chain: Vec<String> = Vec::new();
        self.collect_object_chain(obj, &mut props, &mut required, &mut ref_chain)?;
        if props
            .keys()
            .any(|name| name.is_empty() || name.starts_with('$'))
        {
            return None;
        }
        let pushed = ref_chain.len();
        self.stack.extend(ref_chain);
        let mut fields = BTreeMap::new();
        for (name, schema) in &props {
            let ty = self.ty(schema);
            let field = if required.contains(name) {
                FieldDef::req(ty)
            } else {
                FieldDef::opt(ty)
            };
            fields.insert(name.clone(), field);
        }
        self.stack.truncate(self.stack.len() - pushed);
        Some(StructTy { fields })
    }

    /// `anyOf`/`oneOf`: nullable, closed string set, tagged union, or opaque.
    fn alternatives(&mut self, alts: &[Value]) -> Ty {
        let is_null = |v: &Value| v.get("type").and_then(Value::as_str) == Some("null");
        if let [a, b] = alts {
            match (is_null(a), is_null(b)) {
                (false, true) => return nullable(self.ty(a)),
                (true, false) => return nullable(self.ty(b)),
                _ => {}
            }
        }
        let consts: Option<Vec<Value>> = alts
            .iter()
            .map(|a| {
                if a.as_object().is_some_and(|o| self.is_opaque(o)) {
                    return None;
                }
                a.get("const")
                    .cloned()
                    .or_else(|| match a.get("enum").and_then(Value::as_array) {
                        Some(one) if one.len() == 1 => one.first().cloned(),
                        _ => None,
                    })
            })
            .collect();
        if let Some(consts) = consts {
            return closed(&consts);
        }
        self.union(alts).map_or(Ty::Any, Ty::Union)
    }

    /// A `oneOf`/`anyOf` of objects that all carry one required constant string
    /// tag field.
    fn union(&mut self, alts: &[Value]) -> Option<UnionTy> {
        let objects: Vec<&Map<String, Value>> =
            alts.iter().map(Value::as_object).collect::<Option<_>>()?;
        let tag_of = |o: &Map<String, Value>| -> Vec<(String, String)> {
            o.get("properties")
                .and_then(Value::as_object)
                .into_iter()
                .flatten()
                .filter_map(|(k, v)| Some((k.clone(), v.get("const")?.as_str()?.to_owned())))
                .collect()
        };
        let first = tag_of(objects.first()?);
        let kind_field = first
            .iter()
            .map(|(k, _)| k)
            .find(|k| {
                !k.is_empty()
                    && !k.starts_with('$')
                    && objects
                        .iter()
                        .all(|o| tag_of(o).iter().any(|(t, _)| t == *k))
            })?
            .clone();
        let mut variants = BTreeMap::new();
        for o in objects {
            let tag = tag_of(o).into_iter().find(|(k, _)| *k == kind_field)?.1;
            let mut st = self.fields(o)?;
            // The discriminator must be required in every branch; otherwise a
            // document omitting it would be accepted by the JSON Schema but
            // refused by `Ty::Union`.
            if !st.fields.get(&kind_field).is_some_and(|f| f.required) {
                return None;
            }
            st.fields.remove(&kind_field);
            if variants.insert(tag, st).is_some() {
                return None;
            }
        }
        // Variants must agree on every field they share.
        let mut seen: BTreeMap<&String, &FieldDef> = BTreeMap::new();
        for st in variants.values() {
            for (name, field) in &st.fields {
                if seen.insert(name, field).is_some_and(|prev| prev != field) {
                    return None;
                }
            }
        }
        Some(UnionTy {
            kind_field,
            variants,
        })
    }
}

/// Exhaustive float scanner over every reachable subschema from the root.
/// Running independently of type derivation guarantees no combinator, sibling
/// constraint, or opaque fallback can hide a float.
struct FloatScanner<'a> {
    defs: &'a Map<String, Value>,
    stack: Vec<String>,
    at: Vec<String>,
    float_width: Option<FloatWidth>,
    float_paths: BTreeSet<String>,
}

impl FloatScanner<'_> {
    fn record_float(&mut self, obj: &Map<String, Value>) {
        let width = float_width_of(obj);
        self.float_paths.insert(format_pointer(&self.at));
        self.float_width = Some(match (self.float_width, width) {
            (Some(FloatWidth::F64), _) | (_, FloatWidth::F64) => FloatWidth::F64,
            _ => FloatWidth::F32,
        });
    }

    fn scan(&mut self, schema: &Value) {
        let Some(obj) = schema.as_object() else {
            return;
        };
        if let Some(Value::Array(parts)) = obj.get("allOf") {
            for p in parts {
                self.scan(p);
            }
        }
        if let Some(Value::Array(alts)) = obj.get("anyOf") {
            for alt in alts {
                self.scan(alt);
            }
        }
        if let Some(Value::Array(alts)) = obj.get("oneOf") {
            for alt in alts {
                self.scan(alt);
            }
        }
        for key in ["if", "then", "else"] {
            if let Some(sub) = obj.get(key) {
                self.scan(sub);
            }
        }
        if let Some(Value::Object(deps)) = obj.get("dependentSchemas") {
            for sub in deps.values() {
                self.scan(sub);
            }
        }
        if let Some(ref_name) = target(obj)
            && !self.stack.iter().any(|n| n == ref_name)
            && let Some(def) = self.defs.get(ref_name)
        {
            self.stack.push(ref_name.to_owned());
            self.scan(def);
            self.stack.pop();
        }
        let type_is_number = match obj.get("type") {
            Some(Value::String(t)) => t == "number",
            Some(Value::Array(types)) => types.iter().any(|t| t.as_str() == Some("number")),
            _ => false,
        };
        let literal_has_float = obj.get("const").is_some_and(value_contains_float)
            || obj
                .get("enum")
                .and_then(Value::as_array)
                .is_some_and(|vals| vals.iter().any(value_contains_float));
        if type_is_number || literal_has_float {
            self.record_float(obj);
        }
        for key in ["items", "contains", "unevaluatedItems"] {
            if let Some(sub) = obj.get(key)
                && sub.is_object()
            {
                self.at.push("*".to_owned());
                self.scan(sub);
                self.at.pop();
            }
        }
        if let Some(Value::Array(prefix)) = obj.get("prefixItems") {
            for (i, item) in prefix.iter().enumerate() {
                self.at.push(i.to_string());
                self.scan(item);
                self.at.pop();
            }
        }
        if let Some(Value::Object(props)) = obj.get("properties") {
            for (name, sub) in props {
                self.at.push(name.clone());
                self.scan(sub);
                self.at.pop();
            }
        }
        for key in ["additionalProperties", "unevaluatedProperties"] {
            if let Some(addl) = obj.get(key)
                && addl.is_object()
            {
                self.at.push("*".to_owned());
                self.scan(addl);
                self.at.pop();
            }
        }
        if let Some(Value::Object(patterns)) = obj.get("patternProperties") {
            for sub in patterns.values() {
                self.at.push("*".to_owned());
                self.scan(sub);
                self.at.pop();
            }
        }
    }
}

fn float_width_of(obj: &Map<String, Value>) -> FloatWidth {
    match obj.get("format").and_then(Value::as_str) {
        Some("float") => FloatWidth::F32,
        _ => FloatWidth::F64,
    }
}

/// Whether a JSON literal value contains a non-integer number (including
/// integral floats such as `1.0` that `serde_json` parses as float).
fn value_contains_float(v: &Value) -> bool {
    match v {
        Value::Number(n) => n.as_i64().is_none() && n.as_u64().is_none(),
        Value::Array(items) => items.iter().any(value_contains_float),
        Value::Object(map) => map.values().any(value_contains_float),
        _ => false,
    }
}

/// Flattens nested `Ty::Nullable` so derived types always satisfy
/// [`validate_spec`](super::validate_spec).
fn nullable(inner: Ty) -> Ty {
    match inner {
        Ty::Nullable(inner) => Ty::Nullable(inner),
        other => Ty::Nullable(Box::new(other)),
    }
}

/// Formats `at` as a JSON Pointer-style path (`"/a/b"`, `"/"` at root).
fn format_pointer(at: &[String]) -> String {
    if at.is_empty() {
        return "/".to_owned();
    }
    let mut out = String::new();
    for seg in at {
        out.push('/');
        for ch in seg.chars() {
            match ch {
                '~' => out.push_str("~0"),
                '/' => out.push_str("~1"),
                _ => out.push(ch),
            }
        }
    }
    out
}

/// The `$defs` name a `$ref` points at.
fn target(obj: &Map<String, Value>) -> Option<&str> {
    obj.get("$ref")?.as_str()?.strip_prefix("#/$defs/")
}

/// Whether an object schema allows arbitrary dynamic keys.
fn is_open_object(obj: &Map<String, Value>) -> bool {
    let open = obj
        .get("additionalProperties")
        .is_some_and(|a| a.is_object() || a == &Value::Bool(true));
    open || obj.contains_key("patternProperties")
}

/// A closed set of string constants (opaque if empty or if any value is not a
/// string).
fn closed(values: &[Value]) -> Ty {
    if values.is_empty() {
        return Ty::Any;
    }
    let names: Option<BTreeSet<String>> = values
        .iter()
        .map(|v| v.as_str().map(str::to_owned))
        .collect();
    names.map_or(Ty::Any, |n| Ty::Enum(n.into_iter().collect()))
}

/// Parses an integer lower bound (`>= v` if `inclusive`, else `> v`) as an
/// `i128`.
fn int_lower_bound(v: &Value, inclusive: bool) -> Option<i128> {
    let n = v.as_number()?;
    if let Some(i) = n.as_i64() {
        return Some(i128::from(i) + i128::from(!inclusive));
    }
    if let Some(u) = n.as_u64() {
        return Some(i128::from(u) + i128::from(!inclusive));
    }
    let f = n.as_f64()?;
    if !f.is_finite() {
        return None;
    }
    let bound = if inclusive { f.ceil() } else { f.floor() + 1.0 };
    #[allow(clippy::cast_precision_loss)]
    let safe = SAFE_INT as f64;
    if bound > safe {
        return Some(i128::from(SAFE_INT) + 1);
    }
    if bound < -safe {
        return Some(-i128::from(SAFE_INT));
    }
    #[allow(clippy::cast_possible_truncation)]
    Some(bound as i128)
}

/// Parses an integer upper bound (`<= v` if `inclusive`, else `< v`) as an
/// `i128`.
fn int_upper_bound(v: &Value, inclusive: bool) -> Option<i128> {
    let n = v.as_number()?;
    if let Some(i) = n.as_i64() {
        return Some(i128::from(i) - i128::from(!inclusive));
    }
    if let Some(u) = n.as_u64() {
        return Some(i128::from(u) - i128::from(!inclusive));
    }
    let f = n.as_f64()?;
    if !f.is_finite() {
        return None;
    }
    let bound = if inclusive { f.floor() } else { f.ceil() - 1.0 };
    #[allow(clippy::cast_precision_loss)]
    let safe = SAFE_INT as f64;
    if bound < -safe {
        return Some(-i128::from(SAFE_INT) - 1);
    }
    if bound > safe {
        return Some(i128::from(SAFE_INT));
    }
    #[allow(clippy::cast_possible_truncation)]
    Some(bound as i128)
}

/// An integer within the schema's bounds, else its format's, intersected with
/// the kit's exact safe integer range.
fn integer(obj: &Map<String, Value>) -> Ty {
    let safe = i128::from(SAFE_INT);
    let (fmin, fmax) = match obj.get("format").and_then(Value::as_str) {
        Some("int8") => (i128::from(i8::MIN), i128::from(i8::MAX)),
        Some("uint8") => (0, i128::from(u8::MAX)),
        Some("int16") => (i128::from(i16::MIN), i128::from(i16::MAX)),
        Some("uint16") => (0, i128::from(u16::MAX)),
        Some("int32") => (i128::from(i32::MIN), i128::from(i32::MAX)),
        Some("uint32") => (0, i128::from(u32::MAX)),
        Some(f) if f.starts_with("uint") => (0, safe),
        _ => (-safe, safe),
    };
    let mut explicit_lo: Option<i128> = None;
    let mut explicit_hi: Option<i128> = None;
    if let Some(v) = obj.get("minimum") {
        let Some(b) = int_lower_bound(v, true) else {
            return Ty::Any;
        };
        explicit_lo = Some(explicit_lo.map_or(b, |cur| cur.max(b)));
    }
    if let Some(v) = obj.get("exclusiveMinimum") {
        let Some(b) = int_lower_bound(v, false) else {
            return Ty::Any;
        };
        explicit_lo = Some(explicit_lo.map_or(b, |cur| cur.max(b)));
    }
    if let Some(v) = obj.get("maximum") {
        let Some(b) = int_upper_bound(v, true) else {
            return Ty::Any;
        };
        explicit_hi = Some(explicit_hi.map_or(b, |cur| cur.min(b)));
    }
    if let Some(v) = obj.get("exclusiveMaximum") {
        let Some(b) = int_upper_bound(v, false) else {
            return Ty::Any;
        };
        explicit_hi = Some(explicit_hi.map_or(b, |cur| cur.min(b)));
    }
    // Format supplies missing bounds; explicit bounds override format bounds.
    let lo = explicit_lo.unwrap_or(fmin).max(-safe);
    let hi = explicit_hi.unwrap_or(fmax).min(safe);
    if lo > hi {
        return Ty::Any;
    }
    #[allow(clippy::cast_possible_truncation)]
    Ty::Int {
        min: lo as i64,
        max: hi as i64,
    }
}
