//! Shorthand expansion: codec keys in one layer's patch become ordinary
//! patch members before the engine parses the patch.
//!
//! For each record edit carrying a codec's keys, the codec expands the
//! shorthand against the record as earlier layers composed it, the kit
//! diffs the expansion into a sparse patch of the codec's declared fields,
//! and those members join the plain ones. Plain members may not touch the
//! codec's fields, and the expansion may not touch anything else, so the
//! merge never overwrites and provenance sees ordinary writes.
//!
//! A row added under the bound table's `$add` has no base: a codec that
//! offers [`ShorthandCodec::expand_new`](crate::codec::ShorthandCodec::expand_new)
//! turns the shorthand and the row's plain members into the complete row,
//! which may differ from the plain members only in the codec's fields.
//! Every other complete value (`$replace`, an enclosing table's `$add`, a
//! mod-added document) has nowhere to expand a shorthand, so one there is
//! refused.
//!
//! One walk serves every site: it follows each binding's record path
//! ([`Binding::record_path`]) through struct fields and the rows of
//! enclosing tables, so pointers name the member the author wrote.

use crate::codec::CodecCx;
use crate::content::{Binding, Here, Sites, by_field, into_rows, records};
use crate::diff::diff;
use crate::error::{PatchError, PatchErrorKind, Seg};
use crate::key::Key;
use crate::node::Node;
use crate::patch::{Patch, to_json};
use crate::report::KitPackErrorKind;
use crate::source::RelPath;
use crate::ty::{DocSpec, Encoding, Extras, Rows, TableSpec, Ty};
use crate::wire::{Cx, Mode, decode, encode};
use kit_diag::JsonPointer;
use serde_json::{Map, Value};
use std::collections::{BTreeMap, BTreeSet};

/// A shorthand failure, located inside one patch file.
pub(crate) struct Failure {
    /// File name inside a merged directory (empty for one-file documents).
    pub(crate) member: String,
    /// Pointer inside that file.
    pub(crate) pointer: JsonPointer,
    /// What went wrong.
    pub(crate) kind: Box<KitPackErrorKind>,
}

/// What every expansion of one layer shares.
pub(crate) struct LayerCx<'a> {
    pub(crate) doc: &'a str,
    pub(crate) spec: &'a DocSpec,
    pub(crate) layer: usize,
    pub(crate) caps: &'a BTreeSet<String>,
    pub(crate) assets: &'a BTreeMap<RelPath, usize>,
}

/// What the walk does with the shorthand it meets.
enum Pass<'a> {
    /// Expand it against the composed document.
    Expand(&'a LayerCx<'a>),
    /// Remove it, for a shape check that has no base: codec keys leave
    /// record edits, and `$add` rows that use a shorthand leave the patch.
    Strip,
    /// Detect whether the patch touches a record edit or bound `$add`
    /// shorthand below an absent or missing node; complete-value
    /// shorthands (`$replace`, enclosing `$add`) still fail at once.
    Detect(bool),
}

type Located = (JsonPointer, KitPackErrorKind);

/// Rewrites `files` (patch values by merged-directory member, `""` for a
/// one-file document) in place, expanding every binding's shorthand
/// against `node`, the document as composed so far.
pub(crate) fn expand(
    cx: &LayerCx<'_>,
    bindings: &[&Binding],
    node: &Node,
    files: &mut BTreeMap<String, Value>,
) -> Result<(), Failure> {
    walk_files(Pass::Expand(cx), &cx.spec.root, bindings, Some(node), files)
}

/// Removes every binding's shorthand from `files` for a shape check
/// without a base, refusing shorthand inside complete values as
/// composition would.
pub(crate) fn strip(
    spec: &DocSpec,
    bindings: &[&Binding],
    files: &mut BTreeMap<String, Value>,
) -> Result<(), Failure> {
    walk_files(Pass::Strip, &spec.root, bindings, None, files)
}

/// The first shorthand inside `value`, a complete document of root type
/// `root` (a mod-added family member): its pointer and codec.
pub(crate) fn in_complete(
    root: &Ty,
    bindings: &[&Binding],
    value: &Value,
) -> Option<(JsonPointer, &'static str)> {
    let sites = Sites::new(bindings.iter().copied());
    find_complete(&sites.root(), root, value)
}

fn walk_files(
    mut pass: Pass<'_>,
    root: &Ty,
    bindings: &[&Binding],
    node: Option<&Node>,
    files: &mut BTreeMap<String, Value>,
) -> Result<(), Failure> {
    let sites = Sites::new(bindings.iter().copied());
    let here = sites.root();
    for (member, value) in files.iter_mut() {
        walk(
            &mut pass,
            &here,
            root,
            node,
            None,
            value,
            &JsonPointer::root(),
        )
        .map_err(|(pointer, kind)| Failure {
            member: member.clone(),
            pointer,
            kind: Box::new(kind),
        })?;
    }
    Ok(())
}

fn without_base(codec: &'static str) -> KitPackErrorKind {
    KitPackErrorKind::ShorthandWithoutBase { codec }
}

/// Walks `patch`, a patch of `ty` at `at` (`node` is the composed value
/// there, `key` the record key when `ty` is a table row).
fn walk(
    pass: &mut Pass<'_>,
    here: &[Here<'_>],
    ty: &Ty,
    node: Option<&Node>,
    key: Option<&Key>,
    patch: &mut Value,
    at: &JsonPointer,
) -> Result<(), Located> {
    let Value::Object(obj) = patch else {
        return Ok(());
    };
    if here.is_empty() {
        return Ok(());
    }
    if let Some(whole) = obj.get("$replace") {
        // A complete value; the engine refuses anything beside it.
        if let Some((pointer, codec)) = find_complete(here, ty, whole) {
            return Err((at.child("$replace").join(&pointer), without_base(codec)));
        }
        return Ok(());
    }
    if let Pass::Expand(_) = pass
        && matches!(node, None | Some(Node::Prim(Value::Null)))
    {
        let mut detect = Pass::Detect(false);
        walk(&mut detect, here, ty, None, key, patch, at)?;
        if matches!(detect, Pass::Detect(true)) {
            return Err((
                at.clone(),
                KitPackErrorKind::Patch(PatchErrorKind::SparseOnAbsent),
            ));
        }
        return Ok(());
    }
    let ty = ty.unwrap_nullable();
    match ty {
        Ty::Struct(st) => {
            for (field, sub) in by_field(here) {
                let (Some(value), Some(def)) = (obj.get_mut(field), st.fields.get(field)) else {
                    continue;
                };
                let child = match node {
                    Some(Node::Struct(m)) => m.get(field),
                    _ => None,
                };
                walk(pass, &sub, &def.ty, child, None, value, &at.child(field))?;
            }
            for binding in records(here) {
                let codec = binding.codec.as_ref();
                match (&mut *pass, node) {
                    (Pass::Expand(cx), Some(current)) => {
                        expand_record(cx, binding, key, ty, current, obj)
                            .map_err(|(field, kind)| (at.child(field), kind))?;
                    }
                    (Pass::Strip, _) => {
                        take(obj, codec.keys());
                    }
                    (Pass::Detect(found), _) => {
                        if codec.keys().iter().any(|k| obj.contains_key(*k)) {
                            *found = true;
                        }
                    }
                    (Pass::Expand(_), None) => {
                        if let Some(k) = codec.keys().iter().find(|k| obj.contains_key(**k)) {
                            return Err((at.child(*k), without_base(codec.name())));
                        }
                    }
                }
            }
            Ok(())
        }
        Ty::Table(t) => walk_table(pass, here, t, node, obj, at),
        _ => Ok(()),
    }
}

fn walk_table(
    pass: &mut Pass<'_>,
    here: &[Here<'_>],
    t: &TableSpec,
    node: Option<&Node>,
    obj: &mut Map<String, Value>,
    at: &JsonPointer,
) -> Result<(), Located> {
    let sub = into_rows(here);
    let Rows::Uniform(row_ty) = &t.rows else {
        return Ok(());
    };
    if sub.is_empty() {
        return Ok(());
    }
    if let Some(adds) = obj.get_mut("$add")
        && walk_adds(pass, &sub, t, row_ty, adds, &at.child("$add"))?
    {
        obj.remove("$add");
    }
    let rows = match node {
        Some(Node::Table(table)) => Some(table),
        _ => None,
    };
    for (name, row_patch) in obj.iter_mut() {
        if name.starts_with('$') {
            continue;
        }
        // Keys the engine would reject are left for its parse to report
        // with their own kinds.
        let Ok(key) = t.key.parse_name(name) else {
            continue;
        };
        let row_at = at.child(name.clone());
        let row = rows.and_then(|r| r.rows.get(&key));
        if let (Pass::Expand(_), None) = (&*pass, row) {
            // No record to expand against: a record-edit or bound-`$add`
            // shorthand inside is an edit of a key the base lacks;
            // complete-value shorthands still fail as `ShorthandWithoutBase`,
            // and anything else is left for the engine's apply to report.
            let mut detect = Pass::Detect(false);
            walk(
                &mut detect,
                &sub,
                row_ty,
                None,
                Some(&key),
                row_patch,
                &row_at,
            )?;
            if matches!(detect, Pass::Detect(true)) {
                let kind = KitPackErrorKind::Patch(PatchErrorKind::UnknownKey);
                return Err((row_at, kind));
            }
            continue;
        }
        walk(pass, &sub, row_ty, row, Some(&key), row_patch, &row_at)?;
    }
    Ok(())
}

/// The `$add` of a table on a record path: rows of the bound table may use
/// a shorthand its codec can expand without a base; rows of an enclosing
/// table are complete values all the way down. Returns whether stripping
/// left the `$add` empty.
fn walk_adds(
    pass: &mut Pass<'_>,
    sub: &[Here<'_>],
    t: &TableSpec,
    row_ty: &Ty,
    adds: &mut Value,
    at: &JsonPointer,
) -> Result<bool, Located> {
    let records: Vec<&Binding> = records(sub).collect();
    let deeper: Vec<Here<'_>> = sub.iter().filter(|h| !h.rest.is_empty()).copied().collect();
    let Value::Object(rows) = adds else {
        // Not the engine's `$add` form; its parse reports that, unless a
        // row inside spells a shorthand.
        let used = adds.as_array().and_then(|items| {
            items
                .iter()
                .find_map(|item| records.iter().find(|b| uses(b, item)))
        });
        return match used {
            Some(b) => Err((at.clone(), without_base(b.codec.name()))),
            None => Ok(false),
        };
    };
    let mut dropped = Vec::new();
    for (name, row) in rows.iter_mut() {
        let row_at = at.child(name.clone());
        if let Some((pointer, codec)) = find_complete(&deeper, row_ty, row) {
            return Err((row_at.join(&pointer), without_base(codec)));
        }
        let used: Vec<&Binding> = records.iter().copied().filter(|b| uses(b, row)).collect();
        if used.is_empty() {
            continue;
        }
        match &mut *pass {
            Pass::Expand(cx) => {
                // Keys the engine would reject are left for its parse.
                if let Ok(key) = t.key.parse_name(name) {
                    expand_added(cx, &used, &key, row_ty, row)
                        .map_err(|(pointer, kind)| (row_at.join(&pointer), kind))?;
                }
            }
            Pass::Strip => dropped.push(name.clone()),
            Pass::Detect(found) => *found = true,
        }
    }
    let emptied = !dropped.is_empty() && dropped.len() == rows.len();
    for name in dropped {
        rows.remove(&name);
    }
    Ok(emptied)
}

fn uses(binding: &Binding, row: &Value) -> bool {
    first_key(binding, row).is_some()
}

/// The first of `binding`'s keys that `row` (an object) holds.
fn first_key(binding: &Binding, row: &Value) -> Option<&'static str> {
    let obj = row.as_object()?;
    binding
        .codec
        .keys()
        .iter()
        .copied()
        .find(|k| obj.contains_key(*k))
}

/// The first shorthand inside `value`, a complete value of `ty` (wire
/// form), on any record path in `here`.
fn find_complete(here: &[Here<'_>], ty: &Ty, value: &Value) -> Option<(JsonPointer, &'static str)> {
    match (ty.unwrap_nullable(), value) {
        (Ty::Struct(st), Value::Object(obj)) => {
            for binding in records(here) {
                if let Some(k) = first_key(binding, value) {
                    return Some((JsonPointer::root().child(k), binding.codec.name()));
                }
            }
            by_field(here).into_iter().find_map(|(field, sub)| {
                let inner = obj.get(field)?;
                let def = st.fields.get(field)?;
                find_complete(&sub, &def.ty, inner)
                    .map(|(p, codec)| (JsonPointer::root().child(field).join(&p), codec))
            })
        }
        (Ty::Table(t), _) => {
            let sub = into_rows(here);
            let Rows::Uniform(row_ty) = &t.rows else {
                return None;
            };
            if sub.is_empty() {
                return None;
            }
            let rows: Vec<(String, &Value)> = match (&t.encoding, value) {
                (Encoding::KeyedArray { .. }, Value::Array(items)) => items
                    .iter()
                    .enumerate()
                    .map(|(i, v)| (i.to_string(), v))
                    .collect(),
                (Encoding::MapObject, Value::Object(m)) => {
                    m.iter().map(|(k, v)| (k.clone(), v)).collect()
                }
                _ => return None,
            };
            rows.into_iter().find_map(|(token, row)| {
                find_complete(&sub, row_ty, row)
                    .map(|(p, codec)| (JsonPointer::root().child(token).join(&p), codec))
            })
        }
        _ => None,
    }
}

/// Expands the shorthands of `used` (each codec bound to these records
/// whose keys `row` holds, in binding order) in a row added under `$add`,
/// replacing `row` with the complete row. Errors are relative to the row.
fn expand_added(
    cx: &LayerCx<'_>,
    used: &[&Binding],
    key: &Key,
    row_ty: &Ty,
    row: &mut Value,
) -> Result<(), Located> {
    let Value::Object(obj) = row else {
        return Ok(());
    };
    let codec_cx = CodecCx {
        doc: cx.doc,
        key: Some(key),
        layer: cx.layer,
        assets: cx.assets,
    };
    let mut firsts = Vec::with_capacity(used.len());
    for (i, binding) in used.iter().enumerate() {
        let codec = binding.codec.as_ref();
        let shorthand = take(obj, codec.keys());
        let Some(first) = shorthand.keys().next().cloned() else {
            continue;
        };
        let here = JsonPointer::root().child(first.clone());
        // Codecs still to run keep their keys out of this one's view.
        let later: Vec<&str> = used[i + 1..]
            .iter()
            .flat_map(|b| b.codec.keys().iter().copied())
            .collect();
        let waiting = take(obj, &later);
        if let Some(field) = codec.writes().iter().find(|w| obj.contains_key(**w)) {
            let kind = KitPackErrorKind::ShorthandConflict {
                codec: codec.name(),
                field: (*field).to_owned(),
            };
            return Err((JsonPointer::root().child(*field), kind));
        }
        let expanded = match codec.expand_new(&codec_cx, &shorthand, obj) {
            None => return Err((here, without_base(codec.name()))),
            Some(Err(e)) => return Err((here, KitPackErrorKind::Shorthand(e.into()))),
            Some(Ok(Value::Object(expanded))) => expanded,
            Some(Ok(_)) => {
                let kind = PatchErrorKind::WrongType(crate::error::Expected::Object);
                return Err((here, KitPackErrorKind::Patch(kind)));
            }
        };
        let outside = expanded
            .iter()
            .find(|(k, v)| !codec.writes().contains(&k.as_str()) && obj.get(*k) != Some(*v))
            .map(|(k, _)| k)
            .or_else(|| obj.keys().find(|k| !expanded.contains_key(*k)));
        if let Some(field) = outside {
            let kind = KitPackErrorKind::ShorthandOutsideWrites {
                codec: codec.name(),
                field: field.clone(),
            };
            return Err((here, kind));
        }
        *obj = expanded;
        obj.extend(waiting);
        firsts.push((codec.writes(), here));
    }
    let wire_cx = Cx {
        floats: cx.spec.floats,
        mode: Mode::Patch(cx.caps),
        extras: Extras::Refuse,
    };
    // The engine decodes the row again; a failure in a field a codec wrote
    // is blamed on its shorthand, anything else is left to the engine,
    // which locates it at the member the author wrote.
    if let Err(e) = decode(row_ty, row, &wire_cx)
        && let Some(field) = concerned_field(&e)
        && let Some((_, here)) = firsts.iter().find(|(writes, _)| writes.contains(&field))
    {
        return Err((here.clone(), KitPackErrorKind::Patch(e.kind)));
    }
    Ok(())
}

/// Removes `keys` from `obj`, returning what they held.
fn take(obj: &mut Map<String, Value>, keys: &[&str]) -> Map<String, Value> {
    let mut out = Map::new();
    for k in keys {
        if let Some(v) = obj.remove(*k) {
            out.insert((*k).to_owned(), v);
        }
    }
    out
}

/// The record field a decode error is about: its first step, or the field
/// its kind names.
fn concerned_field(e: &PatchError) -> Option<&str> {
    if let Some(Seg::Field(f)) = e.path.first() {
        return Some(f);
    }
    match &e.kind {
        PatchErrorKind::MissingField(f)
        | PatchErrorKind::UnknownField(f)
        | PatchErrorKind::ReadOnlyField(f)
        | PatchErrorKind::MissingCapability { field: f, .. } => Some(f),
        _ => None,
    }
}

/// Expands one record's shorthand into `record` (the record's patch
/// object). Errors name the offending member of the record.
fn expand_record(
    cx: &LayerCx<'_>,
    binding: &Binding,
    key: Option<&Key>,
    ty: &Ty,
    current: &Node,
    record: &mut Map<String, Value>,
) -> Result<(), (String, KitPackErrorKind)> {
    let codec = binding.codec.as_ref();
    let shorthand = take(record, codec.keys());
    let Some(first) = shorthand.keys().next().cloned() else {
        return Ok(());
    };
    if let Some(field) = codec.writes().iter().find(|w| record.contains_key(**w)) {
        let kind = KitPackErrorKind::ShorthandConflict {
            codec: codec.name(),
            field: (*field).to_owned(),
        };
        return Err(((*field).to_owned(), kind));
    }
    let codec_cx = CodecCx {
        doc: cx.doc,
        key,
        layer: cx.layer,
        assets: cx.assets,
    };
    let base = encode(ty, current);
    let expanded = codec
        .expand(&codec_cx, &base, &shorthand)
        .map_err(|e| (first.clone(), KitPackErrorKind::Shorthand(e.into())))?;
    let wire_cx = Cx {
        floats: cx.spec.floats,
        mode: Mode::Base,
        extras: cx.spec.extras,
    };
    let node = decode(ty, &expanded, &wire_cx)
        .map_err(|e| (first.clone(), KitPackErrorKind::Patch(e.kind)))?;
    let change = diff(ty, current, &node, cx.caps).map_err(|e| {
        let kind = match e.path.first() {
            Some(Seg::Field(field)) if !codec.writes().contains(&field.as_str()) => {
                KitPackErrorKind::ShorthandOutsideWrites {
                    codec: codec.name(),
                    field: field.clone(),
                }
            }
            None => match e.kind {
                // A field of the record outside the declared ones (an extra the
                // root document kept) changed or vanished.
                PatchErrorKind::UnknownField(field) => KitPackErrorKind::ShorthandOutsideWrites {
                    codec: codec.name(),
                    field,
                },
                PatchErrorKind::UnwritableChanged(field)
                    if !codec.writes().contains(&field.as_str()) =>
                {
                    KitPackErrorKind::ShorthandOutsideWrites {
                        codec: codec.name(),
                        field,
                    }
                }
                kind => KitPackErrorKind::Patch(kind),
            },
            _ => KitPackErrorKind::Patch(e.kind),
        };
        (first.clone(), kind)
    })?;
    let fields = match change {
        None => return Ok(()),
        Some(Patch::Fields(fields)) => fields,
        Some(_) => {
            let kind = KitPackErrorKind::ShorthandOutsideWrites {
                codec: codec.name(),
                field: String::new(),
            };
            return Err((first, kind));
        }
    };
    if let Some(field) = fields
        .keys()
        .find(|f| !codec.writes().contains(&f.as_str()))
    {
        let kind = KitPackErrorKind::ShorthandOutsideWrites {
            codec: codec.name(),
            field: field.clone(),
        };
        return Err((first, kind));
    }
    if let Value::Object(members) = to_json(ty, &Patch::Fields(fields)) {
        record.extend(members);
    }
    Ok(())
}

struct EncodeCx<'a> {
    doc: &'a str,
    layer: usize,
    assets: &'a BTreeMap<RelPath, usize>,
}

/// Rewrites `wire` (the plain wire patch produced by [`crate::compose::diff_doc`])
/// in place, encoding record edits through bound codecs whose
/// [`ShorthandCodec::encode`](crate::codec::ShorthandCodec::encode) accepts
/// them and round-trips cleanly.
pub(crate) fn encode_wire(
    doc: &str,
    root: &Ty,
    bindings: &[&Binding],
    base: &Node,
    edited: &Node,
    assets: &BTreeMap<RelPath, usize>,
    wire: &mut crate::compose::DocWire,
) {
    let layer = assets.values().copied().max().unwrap_or(0).max(1);
    let cx = EncodeCx { doc, layer, assets };
    let sites = Sites::new(bindings.iter().copied());
    let here = sites.root();
    match wire {
        crate::compose::DocWire::File(value) => {
            walk_encode(&cx, &here, root, base, edited, None, value);
        }
        crate::compose::DocWire::Dir(files) => {
            for value in files.values_mut() {
                walk_encode(&cx, &here, root, base, edited, None, value);
            }
        }
    }
}

fn walk_encode(
    cx: &EncodeCx<'_>,
    here: &[Here<'_>],
    ty: &Ty,
    base: &Node,
    edited: &Node,
    key: Option<&Key>,
    patch: &mut Value,
) {
    if here.is_empty() {
        return;
    }
    let Value::Object(obj) = patch else {
        return;
    };
    if obj.contains_key("$replace") {
        return;
    }
    let ty = ty.unwrap_nullable();
    match (ty, base, edited) {
        (Ty::Struct(st), Node::Struct(b_map), Node::Struct(e_map)) => {
            for (field, sub) in by_field(here) {
                let (Some(patch_sub), Some(def), Some(b_child), Some(e_child)) = (
                    obj.get_mut(field),
                    st.fields.get(field),
                    b_map.get(field),
                    e_map.get(field),
                ) else {
                    continue;
                };
                walk_encode(cx, &sub, &def.ty, b_child, e_child, None, patch_sub);
            }
            let site_codecs: Vec<&Binding> = records(here).collect();
            if site_codecs.is_empty() {
                return;
            }
            let base_val = encode(ty, base);
            let edited_val = encode(ty, edited);
            let (Some(b_obj), Some(e_obj)) = (base_val.as_object(), edited_val.as_object()) else {
                return;
            };
            let mut claimed_writes: BTreeSet<&'static str> = BTreeSet::new();
            for binding in site_codecs {
                let codec = binding.codec.as_ref();
                if !codec.writes().iter().any(|w| obj.contains_key(*w))
                    || codec.writes().iter().any(|w| claimed_writes.contains(*w))
                {
                    continue;
                }
                let mut proj = b_obj.clone();
                for &w in codec.writes() {
                    match e_obj.get(w) {
                        Some(v) => {
                            proj.insert(w.to_owned(), v.clone());
                        }
                        None => {
                            proj.remove(w);
                        }
                    }
                }
                let projected = Value::Object(proj);
                let codec_cx = CodecCx {
                    doc: cx.doc,
                    key,
                    layer: cx.layer,
                    assets: cx.assets,
                };
                let Some(shorthand) = codec.encode(&codec_cx, &base_val, &projected) else {
                    continue;
                };
                let valid_keys = !shorthand.is_empty()
                    && shorthand
                        .keys()
                        .all(|k| codec.keys().contains(&k.as_str()) && !obj.contains_key(k));
                if !valid_keys
                    || !codec
                        .expand(&codec_cx, &base_val, &shorthand)
                        .is_ok_and(|expanded| expanded == projected)
                {
                    continue;
                }
                for &w in codec.writes() {
                    obj.remove(w);
                }
                obj.extend(shorthand);
                claimed_writes.extend(codec.writes().iter().copied());
            }
        }
        (Ty::Table(t), Node::Table(b_tbl), Node::Table(e_tbl)) => {
            let sub = into_rows(here);
            let Rows::Uniform(row_ty) = &t.rows else {
                return;
            };
            if sub.is_empty() {
                return;
            }
            for (name, row_patch) in obj.iter_mut() {
                if name.starts_with('$') {
                    continue;
                }
                let Ok(k) = t.key.parse_name(name) else {
                    continue;
                };
                let (Some(b_row), Some(e_row)) = (b_tbl.rows.get(&k), e_tbl.rows.get(&k)) else {
                    continue;
                };
                walk_encode(cx, &sub, row_ty, b_row, e_row, Some(&k), row_patch);
            }
        }
        _ => {}
    }
}
