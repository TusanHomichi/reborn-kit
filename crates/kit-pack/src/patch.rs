//! The patch language: a typed AST, its context-free parser, and its
//! canonical wire form.
//!
//! [`parse`] needs only the type, the number policy and the capabilities the
//! mod holds, never the base, so it is the fuzzing entrypoint and the half of
//! validation the generated JSON Schema mirrors. Everything that depends on
//! the base happens in [`crate::apply`].
//!
//! Wire forms, by type:
//!
//! - primitive, list, reference, opaque: the value itself (whole write);
//! - struct: `{field: patch}` (sparse) or `{"$replace": value}`; a field may
//!   be `{"$unset": true}` (optional fields) or `null` (nullable fields);
//! - tagged union: `{field: patch}` without the tag edits the current
//!   variant; naming the tag (or `$replace`) replaces the whole value, so no
//!   field survives a variant switch;
//! - set: `{"$add": [...], "$remove": [...]}` or `{"$replace": [...]}`;
//! - grid: `{"cells": [[row, col, value], ...]}` or `{"$replace": rows}`;
//! - table (every encoding): `{"<key>": row patch, "$add": {"<key>": row},
//!   "$delete": [key, ...]}` or `{"$replace": table}`.

use crate::error::{Expected, PatchError, PatchErrorKind, Result, Seg};
use crate::key::{Atom, Key};
use crate::node::Node;
use crate::num::{FloatPolicy, read_int};
use crate::ty::{Access, Extras, FieldDef, StructTy, TableSpec, Ty, UnionTy};
use crate::wire::{Cx, Mode, decode, encode, read_atom};
use serde_json::{Map, Value, json};
use std::collections::{BTreeMap, BTreeSet};

/// A parsed patch.
#[derive(Debug, Clone, PartialEq)]
pub enum Patch {
    /// Write a whole primitive, list, reference, opaque value, or `null`.
    Set(Node),
    /// Replace a whole composite; non-writable fields carry over.
    Replace(Node),
    /// Remove an optional field.
    Unset,
    /// Sparse field edits of a struct or of a union's current variant.
    Fields(BTreeMap<String, Patch>),
    /// Primitive set edits.
    SetOps {
        /// Elements to add.
        add: BTreeSet<Atom>,
        /// Elements to remove.
        remove: BTreeSet<Atom>,
    },
    /// Grid cell writes.
    Cells(BTreeMap<(u32, u32), Value>),
    /// Table edits, additions and deletions.
    Table(TablePatch),
}

/// Edits, additions and deletions of one table.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct TablePatch {
    /// Row patches by key.
    pub edits: BTreeMap<Key, Patch>,
    /// Complete new rows by key.
    pub add: BTreeMap<Key, Node>,
    /// Keys to delete.
    pub delete: BTreeSet<Key>,
}

impl TablePatch {
    /// Whether the patch does nothing.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.edits.is_empty() && self.add.is_empty() && self.delete.is_empty()
    }
}

/// Parse context.
#[derive(Debug, Clone, Copy)]
pub struct PCx<'a> {
    /// Number policy of the document.
    pub floats: FloatPolicy,
    /// Capabilities the mod holds (declared by it and provided by the host).
    pub caps: &'a BTreeSet<String>,
}

impl PCx<'_> {
    fn complete(&self, ty: &Ty, v: &Value) -> Result<Node> {
        decode(
            ty,
            v,
            &Cx {
                floats: self.floats,
                mode: Mode::Patch(self.caps),
                extras: Extras::Refuse,
            },
        )
    }
}

fn object(v: &Value) -> Result<&Map<String, Value>> {
    v.as_object()
        .ok_or_else(|| PatchErrorKind::WrongType(Expected::Object).into())
}

fn replace_only(obj: &Map<String, Value>) -> Result<Option<&Value>> {
    match obj.get("$replace") {
        Some(_) if obj.len() != 1 => Err(PatchErrorKind::ReplaceNotAlone.into()),
        other => Ok(other),
    }
}

/// Parses `v` as a patch of `ty`.
///
/// # Errors
///
/// The first shape violation, at its path.
pub fn parse(ty: &Ty, v: &Value, cx: &PCx<'_>) -> Result<Patch> {
    match ty {
        Ty::Nullable(inner) => {
            if v.is_null() {
                Ok(Patch::Set(Node::Prim(Value::Null)))
            } else {
                parse(inner, v, cx)
            }
        }
        Ty::Struct(st) => parse_struct(ty, st, v, cx),
        Ty::Union(u) => parse_union(ty, u, v, cx),
        Ty::Set(item) => parse_set(ty, item, v, cx),
        Ty::Grid { cell, max_dim } => parse_grid(ty, cell, *max_dim, v, cx),
        Ty::Table(t) => {
            let obj = object(v)?;
            if let Some(r) = replace_only(obj)? {
                return cx
                    .complete(ty, r)
                    .map(Patch::Replace)
                    .map_err(|e| e.at(Seg::Directive("$replace")));
            }
            parse_table(t, obj, cx).map(Patch::Table)
        }
        _ => cx.complete(ty, v).map(Patch::Set),
    }
}

fn not_writable(name: &str, f: &FieldDef) -> PatchError {
    match &f.access {
        Access::Capability(c) => PatchErrorKind::MissingCapability {
            field: name.to_owned(),
            capability: c.clone(),
        },
        _ => PatchErrorKind::ReadOnlyField(name.to_owned()),
    }
    .into()
}

fn parse_field(f: &FieldDef, v: &Value, cx: &PCx<'_>) -> Result<Patch> {
    if let Value::Object(o) = v
        && o.len() == 1
        && let Some(flag) = o.get("$unset")
    {
        if flag != &Value::Bool(true) {
            return Err(PatchErrorKind::BadDirectiveValue("$unset").into());
        }
        if f.required {
            return Err(PatchErrorKind::UnsetRequired(String::new()).into());
        }
        return Ok(Patch::Unset);
    }
    parse(&f.ty, v, cx)
}

/// An error about object member `name` itself, located at that member.
fn member(kind: PatchErrorKind, name: &str) -> PatchError {
    PatchError::new(kind).at(Seg::Field(name.to_owned()))
}

fn parse_fields<'t>(
    obj: &Map<String, Value>,
    lookup: impl Fn(&str) -> Option<&'t FieldDef>,
    cx: &PCx<'_>,
) -> Result<BTreeMap<String, Patch>> {
    let mut out = BTreeMap::new();
    for (k, fv) in obj {
        if k.starts_with('$') {
            return Err(member(PatchErrorKind::UnknownDirective(k.clone()), k));
        }
        let f = lookup(k).ok_or_else(|| member(PatchErrorKind::UnknownField(k.clone()), k))?;
        if !f.writable(cx.caps) {
            return Err(not_writable(k, f));
        }
        let p = parse_field(f, fv, cx).map_err(|e| e.at(Seg::Field(k.clone())))?;
        out.insert(k.clone(), p);
    }
    Ok(out)
}

fn parse_struct(ty: &Ty, st: &StructTy, v: &Value, cx: &PCx<'_>) -> Result<Patch> {
    let obj = object(v)?;
    if let Some(r) = replace_only(obj)? {
        return cx
            .complete(ty, r)
            .map(Patch::Replace)
            .map_err(|e| e.at(Seg::Directive("$replace")));
    }
    parse_fields(obj, |k| st.fields.get(k), cx).map(Patch::Fields)
}

fn parse_union(ty: &Ty, u: &UnionTy, v: &Value, cx: &PCx<'_>) -> Result<Patch> {
    let obj = object(v)?;
    if let Some(r) = replace_only(obj)? {
        return cx
            .complete(ty, r)
            .map(Patch::Replace)
            .map_err(|e| e.at(Seg::Directive("$replace")));
    }
    if obj.contains_key(&u.kind_field) {
        return cx.complete(ty, v).map(Patch::Replace);
    }
    let fields = parse_fields(obj, |k| u.field(k), cx)?;
    let fits = u
        .variants
        .values()
        .any(|variant| obj.keys().all(|k| variant.fields.contains_key(k)));
    if !fits {
        return Err(PatchErrorKind::FieldsSpanVariants.into());
    }
    Ok(Patch::Fields(fields))
}

fn atoms(item: &Ty, v: &Value, name: &'static str, floats: FloatPolicy) -> Result<BTreeSet<Atom>> {
    let arr = v
        .as_array()
        .ok_or(PatchErrorKind::BadDirectiveValue(name))
        .map_err(|e| PatchError::new(e).at(Seg::Directive(name)))?;
    if arr.is_empty() {
        return Err(PatchErrorKind::EmptyDirective(name).into());
    }
    let mut out = BTreeSet::new();
    for (i, x) in arr.iter().enumerate() {
        let atom = read_atom(item, x, floats).map_err(|e| {
            PatchError::new(e)
                .at(Seg::Index(i))
                .at(Seg::Directive(name))
        })?;
        if !out.insert(atom) {
            return Err(PatchError::new(PatchErrorKind::DuplicateElement).at(Seg::Directive(name)));
        }
    }
    Ok(out)
}

fn parse_set(ty: &Ty, item: &Ty, v: &Value, cx: &PCx<'_>) -> Result<Patch> {
    let obj = object(v)?;
    if let Some(r) = replace_only(obj)? {
        return cx
            .complete(ty, r)
            .map(Patch::Replace)
            .map_err(|e| e.at(Seg::Directive("$replace")));
    }
    if obj.is_empty() {
        return Err(PatchErrorKind::EmptyDirective("set patch").into());
    }
    let mut add = BTreeSet::new();
    let mut remove = BTreeSet::new();
    for (k, x) in obj {
        match k.as_str() {
            "$add" => add = atoms(item, x, "$add", cx.floats)?,
            "$remove" => remove = atoms(item, x, "$remove", cx.floats)?,
            other => {
                return Err(member(
                    PatchErrorKind::UnknownDirective(other.to_owned()),
                    other,
                ));
            }
        }
    }
    if add.intersection(&remove).next().is_some() {
        return Err(PatchErrorKind::AddRemoveOverlap.into());
    }
    Ok(Patch::SetOps { add, remove })
}

fn parse_grid(ty: &Ty, cell: &Ty, max_dim: u32, v: &Value, cx: &PCx<'_>) -> Result<Patch> {
    let obj = object(v)?;
    if let Some(r) = replace_only(obj)? {
        return cx
            .complete(ty, r)
            .map(Patch::Replace)
            .map_err(|e| e.at(Seg::Directive("$replace")));
    }
    if let Some(k) = obj.keys().find(|k| *k != "cells") {
        return Err(member(PatchErrorKind::UnknownDirective(k.clone()), k));
    }
    let cells = obj
        .get("cells")
        .ok_or_else(|| PatchErrorKind::MissingField("cells".to_owned()))?
        .as_array()
        .ok_or(PatchErrorKind::BadDirectiveValue("cells"))?;
    if cells.is_empty() {
        return Err(PatchErrorKind::EmptyDirective("cells").into());
    }
    let limit = i64::from(max_dim) - 1;
    let mut out = BTreeMap::new();
    for (i, entry) in cells.iter().enumerate() {
        let at = |e: PatchError| e.at(Seg::Index(i)).at(Seg::Field("cells".to_owned()));
        let triple = match entry.as_array() {
            Some(t) if t.len() == 3 => t,
            _ => return Err(at(PatchErrorKind::BadDirectiveValue("cells").into())),
        };
        let row = read_int(&triple[0], 0, limit, cx.floats).map_err(|e| at(e.into()))?;
        let col = read_int(&triple[1], 0, limit, cx.floats).map_err(|e| at(e.into()))?;
        let value = match cx.complete(cell, &triple[2]).map_err(at)? {
            Node::Prim(p) => p,
            _ => return Err(at(PatchErrorKind::WrongType(Expected::Integer).into())),
        };
        let coord = (
            u32::try_from(row).unwrap_or(u32::MAX),
            u32::try_from(col).unwrap_or(u32::MAX),
        );
        if out.insert(coord, value).is_some() {
            return Err(at(PatchErrorKind::DuplicateCell.into()));
        }
    }
    Ok(Patch::Cells(out))
}

/// Parses a table patch object.
pub(crate) fn parse_table(
    t: &TableSpec,
    obj: &Map<String, Value>,
    cx: &PCx<'_>,
) -> Result<TablePatch> {
    let mut tp = TablePatch::default();
    for (k, x) in obj {
        match k.as_str() {
            "$add" => {
                let at = |e: PatchError| e.at(Seg::Directive("$add"));
                if !t.add {
                    return Err(at(PatchErrorKind::AddNotAllowed.into()));
                }
                let adds = x
                    .as_object()
                    .ok_or_else(|| at(PatchErrorKind::BadDirectiveValue("$add").into()))?;
                if adds.is_empty() {
                    return Err(at(PatchErrorKind::EmptyDirective("$add").into()));
                }
                for (name, rec) in adds {
                    let key = t.key.parse_name(name).map_err(|e| at(e.into()))?;
                    let row_ty = t
                        .row_ty(&key)
                        .ok_or_else(|| at(PatchErrorKind::NoSuchSlot.into()))?;
                    let node = cx
                        .complete(row_ty, rec)
                        .map_err(|e| at(e.at(Seg::Key(key.clone()))))?;
                    tp.add.insert(key, node);
                }
            }
            "$delete" => {
                let at = |e: PatchError| e.at(Seg::Directive("$delete"));
                if !t.delete {
                    return Err(at(PatchErrorKind::DeleteNotAllowed.into()));
                }
                let keys = x
                    .as_array()
                    .ok_or_else(|| at(PatchErrorKind::BadDirectiveValue("$delete").into()))?;
                if keys.is_empty() {
                    return Err(at(PatchErrorKind::EmptyDirective("$delete").into()));
                }
                for (i, kv) in keys.iter().enumerate() {
                    let key = t
                        .key
                        .parse_value(kv, cx.floats)
                        .map_err(|e| at(PatchError::new(e).at(Seg::Index(i))))?;
                    if !tp.delete.insert(key) {
                        return Err(at(PatchErrorKind::DuplicateElement.into()));
                    }
                }
            }
            s if s.starts_with('$') => {
                return Err(member(PatchErrorKind::UnknownDirective(s.to_owned()), s));
            }
            name => {
                let key = t.key.parse_name(name)?;
                let row_ty = t.row_ty(&key).ok_or(PatchErrorKind::NoSuchSlot)?;
                let p = parse(row_ty, x, cx).map_err(|e| e.at(Seg::Key(key.clone())))?;
                tp.edits.insert(key, p);
            }
        }
    }
    let clashes = [
        (
            tp.edits.keys().find(|k| tp.delete.contains(*k)),
            PatchErrorKind::EditAndDelete,
        ),
        (
            tp.edits.keys().find(|k| tp.add.contains_key(*k)),
            PatchErrorKind::EditAndAdd,
        ),
        (
            tp.add.keys().find(|k| tp.delete.contains(*k)),
            PatchErrorKind::AddAndDelete,
        ),
    ];
    for (key, kind) in clashes {
        if let Some(k) = key {
            return Err(PatchError::new(kind).at(Seg::Key(k.clone())));
        }
    }
    Ok(tp)
}

fn strip(ty: &Ty) -> &Ty {
    match ty {
        Ty::Nullable(inner) => inner,
        other => other,
    }
}

/// The canonical wire form of `p` as a patch of `ty`.
#[must_use]
pub fn to_json(ty: &Ty, p: &Patch) -> Value {
    match p {
        Patch::Set(n) => encode(ty, n),
        Patch::Replace(n) => match strip(ty) {
            Ty::Union(_) => encode(ty, n),
            _ => json!({"$replace": encode(ty, n)}),
        },
        Patch::Unset => json!({"$unset": true}),
        Patch::Fields(m) => {
            let field_ty = |k: &str| match strip(ty) {
                Ty::Struct(st) => st.fields.get(k).map(|f| &f.ty),
                Ty::Union(u) => u.field(k).map(|f| &f.ty),
                _ => None,
            };
            Value::Object(
                m.iter()
                    .map(|(k, sub)| (k.clone(), to_json(field_ty(k).unwrap_or(&Ty::Any), sub)))
                    .collect(),
            )
        }
        Patch::SetOps { add, remove } => {
            let mut obj = Map::new();
            if !add.is_empty() {
                obj.insert("$add".into(), add.iter().map(Atom::to_json).collect());
            }
            if !remove.is_empty() {
                obj.insert("$remove".into(), remove.iter().map(Atom::to_json).collect());
            }
            Value::Object(obj)
        }
        Patch::Cells(cells) => json!({
            "cells": cells.iter().map(|((r, c), v)| json!([r, c, v])).collect::<Vec<_>>()
        }),
        Patch::Table(tp) => match strip(ty) {
            Ty::Table(t) => table_to_json(t, tp),
            _ => Value::Null,
        },
    }
}

/// The canonical wire form of a table patch.
#[must_use]
pub fn table_to_json(t: &TableSpec, tp: &TablePatch) -> Value {
    let mut obj = Map::new();
    for (key, p) in &tp.edits {
        let row_ty = t.row_ty(key).unwrap_or(&Ty::Any);
        obj.insert(key.name(), to_json(row_ty, p));
    }
    if !tp.add.is_empty() {
        let adds: Map<String, Value> = tp
            .add
            .iter()
            .map(|(k, n)| (k.name(), encode(t.row_ty(k).unwrap_or(&Ty::Any), n)))
            .collect();
        obj.insert("$add".into(), Value::Object(adds));
    }
    if !tp.delete.is_empty() {
        obj.insert(
            "$delete".into(),
            tp.delete.iter().map(Key::to_json).collect(),
        );
    }
    Value::Object(obj)
}
