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
//! - object with `properties` (optionally combined with a `#/$defs/…` `$ref`)
//!   and no open `additionalProperties`/`patternProperties`: [`Ty::Struct`]
//!   (required as the schema declares);
//! - object with open `additionalProperties` or `patternProperties`: [`Ty::Any`]
//!   (written whole unless promoted to a table, with floats still scanned);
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
//! - single-element `allOf` without `properties`: unwrapped to its element;
//! - `"array"` with `items` and no `prefixItems`: [`Ty::List`];
//! - anything else (untagged/externally tagged enums, tuples, multi-clause
//!   `allOf`, recursive `$ref`s, empty enums, `$`-prefixed property names, or
//!   objects marked with [`SchemaDeriveOptions::opaque_marker`]): [`Ty::Any`],
//!   still scanning the subtree for floats so [`DerivedTy::floats`] and
//!   [`DerivedTy::float_paths`] remain sound for [`wire::decode`](crate::wire::decode).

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
    /// Schema paths (`"/field/sub"`, with `"*"` for list/map elements) where
    /// `"number"` (or fractional literal) nodes were encountered.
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
        at: Vec::new(),
        float_width: None,
        float_paths: Vec::new(),
    };
    let ty = cx.ty(schema);
    let floats = match (options.floats, cx.float_width) {
        (SchemaFloats::Allow, Some(width)) => FloatPolicy::Allow { width },
        _ => FloatPolicy::Disallow,
    };
    DerivedTy {
        ty,
        floats,
        float_paths: cx.float_paths,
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
    /// Current path segments, for float reports.
    at: Vec<String>,
    /// Widest float width seen so far (`F64` dominates `F32`).
    float_width: Option<FloatWidth>,
    /// Paths where a float node was encountered.
    float_paths: Vec<String>,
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
            self.scan_floats_obj(obj);
            return Ty::Any;
        }
        if let Some(Value::Array(parts)) = obj.get("allOf") {
            if let [one] = parts.as_slice()
                && !obj.contains_key("properties")
                && !obj.contains_key("type")
                && !is_open_object(obj)
            {
                return self.ty(one);
            }
            self.scan_floats_obj(obj);
            return Ty::Any;
        }
        if let Some(alts) = obj.get("anyOf").or_else(|| obj.get("oneOf")) {
            let saved_width = self.float_width;
            let saved_paths_len = self.float_paths.len();
            if let Some(alts) = alts.as_array() {
                let ty = self.alternatives(alts);
                if ty != Ty::Any {
                    return ty;
                }
            }
            self.float_width = saved_width;
            self.float_paths.truncate(saved_paths_len);
            self.scan_floats_obj(obj);
            return Ty::Any;
        }
        if let Some(target) = target(obj)
            && !obj.contains_key("properties")
            && !is_open_object(obj)
        {
            return self.with_def(target, |cx, def| cx.ty(def));
        }
        if let Some(c) = obj.get("const") {
            let ty = closed(std::slice::from_ref(c));
            if ty == Ty::Any {
                self.scan_floats_obj(obj);
            }
            return ty;
        }
        if let Some(Value::Array(values)) = obj.get("enum") {
            let ty = closed(values);
            if ty == Ty::Any {
                self.scan_floats_obj(obj);
            }
            return ty;
        }
        match obj.get("type") {
            Some(Value::String(t)) => self.typed(t, obj),
            Some(Value::Array(types)) => self.nullable_type(types, obj),
            _ => {
                self.scan_floats_obj(obj);
                Ty::Any
            }
        }
    }

    fn with_def<R>(&mut self, name: &str, f: impl FnOnce(&mut Self, &Value) -> R) -> R
    where
        R: DefaultAny,
    {
        let Some(def) = self.defs.get(name) else {
            return R::fallback();
        };
        if self.stack.iter().any(|n| n == name) {
            return R::fallback();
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
            "object" => {
                let saved_width = self.float_width;
                let saved_paths_len = self.float_paths.len();
                match self.fields(obj) {
                    Some(st) => Ty::Struct(st),
                    None => {
                        self.float_width = saved_width;
                        self.float_paths.truncate(saved_paths_len);
                        self.scan_floats_obj(obj);
                        Ty::Any
                    }
                }
            }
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
            _ => {
                self.scan_floats_obj(obj);
                Ty::Any
            }
        }
    }

    fn record_float(&mut self, obj: &Map<String, Value>) -> FloatWidth {
        let width = match obj.get("format").and_then(Value::as_str) {
            Some("float") => FloatWidth::F32,
            _ => FloatWidth::F64,
        };
        let ptr = format_pointer(&self.at);
        if self.float_paths.last() != Some(&ptr) {
            self.float_paths.push(ptr);
        }
        self.float_width = Some(match (self.float_width, width) {
            (Some(FloatWidth::F64), _) | (_, FloatWidth::F64) => FloatWidth::F64,
            _ => FloatWidth::F32,
        });
        width
    }

    fn number(&mut self, obj: &Map<String, Value>) -> Ty {
        let width = self.record_float(obj);
        if self.options.floats == SchemaFloats::Disallow {
            return Ty::Any;
        }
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
            self.scan_floats_obj(obj);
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
        self.at.push("*".to_owned());
        let item = self.ty(items);
        self.at.pop();
        Ty::List {
            item: Box::new(item),
            max_items,
        }
    }

    /// The fields of an object schema (its own and a `$ref`'d struct's);
    /// `None` for an opaque-marked object, a map/open object, recursive `$ref`,
    /// invalid field name, or non-struct reference.
    fn fields(&mut self, obj: &Map<String, Value>) -> Option<StructTy> {
        if self.is_opaque(obj) {
            return None;
        }
        let mut props: Map<String, Value> = Map::new();
        let mut required: BTreeSet<String> = BTreeSet::new();
        let ref_name = target(obj).map(str::to_owned);
        if let Some(ref name) = ref_name {
            if self.stack.iter().any(|n| n == name) {
                return None;
            }
            let def = self.defs.get(name)?.as_object()?;
            if self.is_opaque(def) {
                return None;
            }
            collect(def, &mut props, &mut required, false)?;
        }
        collect(obj, &mut props, &mut required, ref_name.is_some())?;
        if props
            .keys()
            .any(|name| name.is_empty() || name.starts_with('$'))
        {
            return None;
        }
        if let Some(name) = ref_name {
            self.stack.push(name);
            let out = self.build_fields(&props, &required);
            self.stack.pop();
            return Some(out);
        }
        Some(self.build_fields(&props, &required))
    }

    fn build_fields(
        &mut self,
        props: &Map<String, Value>,
        required: &BTreeSet<String>,
    ) -> StructTy {
        let mut fields = BTreeMap::new();
        for (name, schema) in props {
            self.at.push(name.clone());
            let ty = self.ty(schema);
            self.at.pop();
            let field = if required.contains(name) {
                FieldDef::req(ty)
            } else {
                FieldDef::opt(ty)
            };
            fields.insert(name.clone(), field);
        }
        StructTy { fields }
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

    /// Walks an opaque schema subtree solely to collect float policy / paths
    /// so `Ty::Any` stays consistent with `wire::decode`'s float check.
    fn scan_floats(&mut self, schema: &Value) {
        if let Some(obj) = schema.as_object() {
            self.scan_floats_obj(obj);
        }
    }

    fn scan_floats_obj(&mut self, obj: &Map<String, Value>) {
        if let Some(Value::Array(parts)) = obj.get("allOf") {
            for p in parts {
                self.scan_floats(p);
            }
        }
        if let Some(Value::Array(alts)) = obj.get("anyOf").or_else(|| obj.get("oneOf")) {
            for alt in alts {
                self.scan_floats(alt);
            }
        }
        if let Some(ref_name) = target(obj) {
            self.with_def(ref_name, |cx, def| cx.scan_floats(def));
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
        if let Some(items) = obj.get("items") {
            self.at.push("*".to_owned());
            self.scan_floats(items);
            self.at.pop();
        }
        if let Some(Value::Array(prefix)) = obj.get("prefixItems") {
            for (i, item) in prefix.iter().enumerate() {
                self.at.push(i.to_string());
                self.scan_floats(item);
                self.at.pop();
            }
        }
        self.scan_object_floats(obj);
    }

    fn scan_object_floats(&mut self, obj: &Map<String, Value>) {
        if let Some(Value::Object(props)) = obj.get("properties") {
            for (name, sub) in props {
                self.at.push(name.clone());
                self.scan_floats(sub);
                self.at.pop();
            }
        }
        if let Some(addl) = obj.get("additionalProperties")
            && addl.is_object()
        {
            self.at.push("*".to_owned());
            self.scan_floats(addl);
            self.at.pop();
        }
        if let Some(Value::Object(patterns)) = obj.get("patternProperties") {
            for sub in patterns.values() {
                self.at.push("*".to_owned());
                self.scan_floats(sub);
                self.at.pop();
            }
        }
    }
}

trait DefaultAny {
    fn fallback() -> Self;
}

impl DefaultAny for Ty {
    fn fallback() -> Self {
        Self::Any
    }
}

impl DefaultAny for () {
    fn fallback() -> Self {}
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

/// Adds an object schema's `properties` and `required` (`None` for any open
/// map, object with dynamic `additionalProperties`/`patternProperties`, or
/// overlapping property definitions when merging with a `$ref`).
fn collect(
    obj: &Map<String, Value>,
    props: &mut Map<String, Value>,
    required: &mut BTreeSet<String>,
    reject_overlap: bool,
) -> Option<()> {
    if is_open_object(obj) {
        return None;
    }
    if let Some(p) = obj.get("properties") {
        let p = p.as_object()?;
        if reject_overlap && p.keys().any(|k| props.contains_key(k)) {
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
/// `i128`, returning `None` if `v` is not a finite number or overflows beyond
/// `SAFE_INT`.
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
