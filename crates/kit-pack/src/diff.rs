//! Reverse diffing: the smallest patch that turns a base value into an
//! edited one. `apply(base, diff(base, x)) == x` is the law the tests prove.

use crate::apply::{carry, writable_part};
use crate::error::{PatchError, PatchErrorKind, Result, Seg};
use crate::key::Key;
use crate::node::{Node, Table};
use crate::patch::{Patch, TablePatch};
use crate::ty::{StructTy, TableSpec, Ty};
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};

fn is_composite(ty: &Ty) -> bool {
    match ty {
        Ty::Nullable(inner) => is_composite(inner),
        Ty::Struct(_) | Ty::Union(_) | Ty::Set(_) | Ty::Grid { .. } | Ty::Table(_) => true,
        _ => false,
    }
}

/// A whole write of `x`. A composite becomes a `$replace` holding only what
/// the patch may write; applying it onto `base` must restore the rest, or
/// the change is not expressible. A non-composite (such as a list) has no
/// `$replace` and cannot carry fields from `base`, so `x` must already be
/// entirely writable.
fn whole(ty: &Ty, base: Option<&Node>, x: &Node, caps: &BTreeSet<String>) -> Result<Patch> {
    if matches!(x, Node::Prim(Value::Null)) || !is_composite(ty) {
        if matches!(x, Node::List(_)) && writable_part(ty, x, caps) != *x {
            return Err(PatchErrorKind::UnwritableChanged("$replace".into()).into());
        }
        return Ok(Patch::Set(x.clone()));
    }
    Ok(Patch::Replace(payload(ty, base, x, caps)?))
}

/// The writable part of `x`, checked to reproduce `x` once applied on `base`.
pub(crate) fn payload(
    ty: &Ty,
    base: Option<&Node>,
    x: &Node,
    caps: &BTreeSet<String>,
) -> Result<Node> {
    let part = writable_part(ty, x, caps);
    let mut applied = part.clone();
    if carry(ty, base, &mut applied, caps).is_err() || applied != *x {
        return Err(PatchErrorKind::UnwritableChanged("$replace".into()).into());
    }
    Ok(part)
}

/// The patch turning `base` into `x`, or `None` when they are equal.
///
/// # Errors
///
/// A change no patch can express: a changed unwritable field (including one
/// a whole replacement could not restore), a forbidden resize, or a moved
/// merged-directory record. A stable table whose order a sparse patch
/// cannot reproduce is replaced whole.
pub fn diff(ty: &Ty, base: &Node, x: &Node, caps: &BTreeSet<String>) -> Result<Option<Patch>> {
    if base == x {
        return Ok(None);
    }
    match (ty, base, x) {
        (Ty::Nullable(_), _, Node::Prim(Value::Null)) => Ok(Some(Patch::Set(x.clone()))),
        (Ty::Nullable(inner), Node::Prim(Value::Null), _) => whole(inner, None, x, caps).map(Some),
        (Ty::Nullable(inner), _, _) => diff(inner, base, x, caps),
        (Ty::Struct(st), Node::Struct(b), Node::Struct(e)) => diff_fields(st, b, e, caps).map(Some),
        (Ty::Union(u), Node::Struct(b), Node::Struct(e)) => {
            let variant = match e.get(&u.kind_field) {
                Some(Node::Prim(Value::String(tag)))
                    if b.get(&u.kind_field) == e.get(&u.kind_field) =>
                {
                    u.variants.get(tag)
                }
                _ => None,
            };
            let Some(variant) = variant else {
                return whole(ty, Some(base), x, caps).map(Some);
            };
            let strip = |m: &BTreeMap<String, Node>| {
                let mut m = m.clone();
                m.remove(&u.kind_field);
                m
            };
            diff_fields(variant, &strip(b), &strip(e), caps).map(Some)
        }
        (Ty::Set(_), Node::Set(b), Node::Set(e)) => Ok(Some(Patch::SetOps {
            add: e.difference(b).cloned().collect(),
            remove: b.difference(e).cloned().collect(),
        })),
        (Ty::Grid { .. }, Node::Grid(b), Node::Grid(e)) => {
            let same_dims =
                b.len() == e.len() && b.iter().zip(e).all(|(br, er)| br.len() == er.len());
            if !same_dims {
                return whole(ty, Some(base), x, caps).map(Some);
            }
            let mut cells = BTreeMap::new();
            for (r, (br, er)) in b.iter().zip(e).enumerate() {
                for (c, (bv, ev)) in br.iter().zip(er).enumerate() {
                    if bv != ev {
                        let coord = (
                            u32::try_from(r).unwrap_or(u32::MAX),
                            u32::try_from(c).unwrap_or(u32::MAX),
                        );
                        cells.insert(coord, ev.clone());
                    }
                }
            }
            Ok(Some(Patch::Cells(cells)))
        }
        (Ty::Table(t), Node::Table(b), Node::Table(e)) => {
            // The sparse diff runs first either way: its resize and
            // writability checks hold for a whole replacement too.
            let sparse = diff_table(t, b, e, caps)?;
            if t.ordered() && !order_kept(b, e) {
                return whole(ty, Some(base), x, caps).map(Some);
            }
            Ok(sparse.map(Patch::Table))
        }
        _ => whole(ty, Some(base), x, caps).map(Some),
    }
}

fn diff_fields(
    st: &StructTy,
    b: &BTreeMap<String, Node>,
    e: &BTreeMap<String, Node>,
    caps: &BTreeSet<String>,
) -> Result<Patch> {
    let names: BTreeSet<&String> = b.keys().chain(e.keys()).collect();
    let mut out = BTreeMap::new();
    for name in names {
        let (bv, ev) = (b.get(name), e.get(name));
        if bv == ev {
            continue;
        }
        let Some(f) = st.fields.get(name) else {
            return Err(PatchErrorKind::UnknownField(name.clone()).into());
        };
        if !f.writable(caps) {
            return Err(PatchErrorKind::UnwritableChanged(name.clone()).into());
        }
        let p = match (bv, ev) {
            (Some(_), None) => Some(Patch::Unset),
            (None, Some(ev)) => {
                Some(whole(&f.ty, None, ev, caps).map_err(|err| err.at(Seg::Field(name.clone())))?)
            }
            (Some(bv), Some(ev)) => {
                diff(&f.ty, bv, ev, caps).map_err(|err| err.at(Seg::Field(name.clone())))?
            }
            (None, None) => None,
        };
        if let Some(p) = p {
            out.insert(name.clone(), p);
        }
    }
    Ok(Patch::Fields(out))
}

/// Whether a sparse patch reproduces `e`'s order: surviving base records
/// keep their base order and added records follow, sorted by key.
fn order_kept(b: &Table, e: &Table) -> bool {
    let added = e.rows.keys().filter(|k| !b.rows.contains_key(*k));
    b.order()
        .filter(|k| e.rows.contains_key(*k))
        .chain(added)
        .eq(e.order())
}

/// The table patch turning `b` into `e`, or `None` when they are equal.
/// Callers have checked [`order_kept`] for ordered tables.
fn diff_table(
    t: &TableSpec,
    b: &Table,
    e: &Table,
    caps: &BTreeSet<String>,
) -> Result<Option<TablePatch>> {
    let deleted: BTreeSet<_> = b
        .rows
        .keys()
        .filter(|k| !e.rows.contains_key(*k))
        .cloned()
        .collect();
    let added: BTreeSet<_> = e
        .rows
        .keys()
        .filter(|k| !b.rows.contains_key(*k))
        .cloned()
        .collect();
    if (!deleted.is_empty() && !t.delete) || (!added.is_empty() && !t.add) {
        return Err(PatchErrorKind::ForbiddenResize.into());
    }
    let mut tp = TablePatch::default();
    for (key, ev) in &e.rows {
        match b.rows.get(key) {
            Some(bv) => {
                if b.home(key) != e.home(key) {
                    return Err(
                        PatchError::new(PatchErrorKind::HomeMoved).at(Seg::Key(key.clone()))
                    );
                }
                let row_ty = t.row_ty(key).ok_or(PatchErrorKind::NoSuchSlot)?;
                if let Some(p) =
                    diff(row_ty, bv, ev, caps).map_err(|err| err.at(Seg::Key(key.clone())))?
                {
                    tp.edits.insert(key.clone(), p);
                }
            }
            None => {
                let row_ty = t.row_ty(key).ok_or(PatchErrorKind::NoSuchSlot)?;
                let row =
                    payload(row_ty, None, ev, caps).map_err(|err| err.at(Seg::Key(key.clone())))?;
                tp.add.insert(key.clone(), row);
            }
        }
    }
    tp.delete = deleted;
    Ok((!tp.is_empty()).then_some(tp))
}

/// A merged-directory diff split into one patch per file: edits and deletes
/// go to the record's base file, additions to its new file. Merged
/// directories are map objects (see [`crate::ty::validate_spec`]), so key
/// order is the only order.
///
/// # Errors
///
/// See [`diff`].
pub(crate) fn diff_dir(
    t: &TableSpec,
    b: &Table,
    e: &Table,
    caps: &BTreeSet<String>,
) -> Result<BTreeMap<String, TablePatch>> {
    let Some(tp) = diff_table(t, b, e, caps)? else {
        return Ok(BTreeMap::new());
    };
    let mut out: BTreeMap<String, TablePatch> = BTreeMap::new();
    fn file(table: &Table, key: &Key) -> String {
        table.home(key).unwrap_or_default().to_owned()
    }
    for (key, p) in tp.edits {
        out.entry(file(b, &key)).or_default().edits.insert(key, p);
    }
    for key in tp.delete {
        out.entry(file(b, &key)).or_default().delete.insert(key);
    }
    for (key, n) in tp.add {
        out.entry(file(e, &key)).or_default().add.insert(key, n);
    }
    Ok(out)
}
