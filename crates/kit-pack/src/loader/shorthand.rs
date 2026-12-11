//! Shorthand expansion: codec keys in one layer's patch become ordinary
//! patch members before the engine parses the patch.
//!
//! For each record edit carrying a codec's keys, the codec expands the
//! shorthand against the record as earlier layers composed it, the kit
//! diffs the expansion into a sparse patch of the codec's declared fields,
//! and those members join the plain ones. Plain members may not touch the
//! codec's fields, and the expansion may not touch anything else, so the
//! merge never overwrites and provenance sees ordinary writes.

use crate::codec::CodecCx;
use crate::content::Binding;
use crate::diff::diff;
use crate::error::PatchErrorKind;
use crate::key::Key;
use crate::node::Node;
use crate::patch::{Patch, to_json};
use crate::report::KitPackErrorKind;
use crate::source::RelPath;
use crate::ty::{DocSpec, Ty};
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

/// Rewrites `files` (patch values by merged-directory member, `""` for a
/// one-file document) in place, expanding every binding's shorthand
/// against `node`, the document as composed so far.
pub(crate) fn expand(
    cx: &LayerCx<'_>,
    bindings: &[&Binding],
    node: &Node,
    files: &mut BTreeMap<String, Value>,
) -> Result<(), Failure> {
    for binding in bindings {
        for (member, value) in files.iter_mut() {
            let fail = |pointer: JsonPointer, kind| Failure {
                member: member.clone(),
                pointer,
                kind: Box::new(kind),
            };
            match &binding.fields {
                None => {
                    let Some(obj) = value.as_object_mut() else {
                        continue;
                    };
                    expand_record(cx, binding, None, &cx.spec.root, node, obj)
                        .map_err(|(field, kind)| fail(JsonPointer::root().child(field), kind))?;
                }
                Some(fields) => {
                    let mut at = JsonPointer::root();
                    let mut table_patch = Some(&mut *value);
                    let mut table_node = Some(node);
                    let mut ty = &cx.spec.root;
                    for f in fields {
                        at = at.child(f.clone());
                        table_patch = table_patch.and_then(|v| v.get_mut(f.as_str()));
                        table_node = table_node.and_then(|n| match n {
                            Node::Struct(m) => m.get(f.as_str()),
                            _ => None,
                        });
                        ty = match ty {
                            Ty::Struct(st) => st.fields.get(f.as_str()).map_or(&Ty::Any, |d| &d.ty),
                            _ => &Ty::Any,
                        };
                    }
                    let (Some(Value::Object(obj)), Ty::Table(t)) = (table_patch, ty) else {
                        continue;
                    };
                    let rows = match table_node {
                        Some(Node::Table(table)) => Some(table),
                        _ => None,
                    };
                    expand_table(cx, binding, t, rows, obj)
                        .map_err(|(ptr, kind)| fail(at.join(&ptr), kind))?;
                }
            }
        }
    }
    Ok(())
}

type Located = (JsonPointer, KitPackErrorKind);

fn expand_table(
    cx: &LayerCx<'_>,
    binding: &Binding,
    t: &crate::ty::TableSpec,
    rows: Option<&crate::node::Table>,
    obj: &mut Map<String, Value>,
) -> Result<(), Located> {
    let keys = binding.codec.keys();
    for directive in ["$add", "$replace"] {
        let complete = obj.get(directive).map(|v| match v {
            Value::Object(m) => m.values().any(|r| has_codec_key(r, keys)),
            Value::Array(a) => a.iter().any(|r| has_codec_key(r, keys)),
            _ => false,
        });
        if complete == Some(true) {
            let kind = KitPackErrorKind::ShorthandWithoutBase {
                codec: binding.codec.name(),
            };
            return Err((JsonPointer::root().child(directive), kind));
        }
    }
    for (name, patch) in obj.iter_mut() {
        if name.starts_with('$') {
            continue;
        }
        let Value::Object(record) = patch else {
            continue;
        };
        if !keys.iter().any(|k| record.contains_key(*k)) {
            continue;
        }
        let at = JsonPointer::root().child(name.clone());
        // Keys and rows the engine would reject are left for its parse and
        // apply to report with their own kinds.
        let Ok(key) = t.key.parse_name(name) else {
            continue;
        };
        let row = rows.and_then(|r| r.rows.get(&key));
        let Some(row) = row else {
            return Err((at, KitPackErrorKind::Patch(PatchErrorKind::UnknownKey)));
        };
        let row_ty = t.row_ty(&key).unwrap_or(&Ty::Any);
        expand_record(cx, binding, Some(&key), row_ty, row, record)
            .map_err(|(field, kind)| (at.child(field), kind))?;
    }
    Ok(())
}

fn has_codec_key(row: &Value, keys: &[&str]) -> bool {
    row.as_object()
        .is_some_and(|m| keys.iter().any(|k| m.contains_key(*k)))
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
    let mut shorthand = Map::new();
    for k in codec.keys() {
        if let Some(v) = record.remove(*k) {
            shorthand.insert((*k).to_owned(), v);
        }
    }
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
    };
    let node = decode(ty, &expanded, &wire_cx)
        .map_err(|e| (first.clone(), KitPackErrorKind::Patch(e.kind)))?;
    let change = diff(ty, current, &node, cx.caps)
        .map_err(|e| (first.clone(), KitPackErrorKind::Patch(e.kind)))?;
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
