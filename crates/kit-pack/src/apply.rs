//! Applying a parsed patch to a decoded value: everything that depends on
//! the base, including the two-tier delete rules and variant safety.

use crate::error::{PatchError, PatchErrorKind, Result, Seg, SegRef, owned_path};
use crate::key::{Atom, Key};
use crate::node::Node;
use crate::patch::{Patch, TablePatch};
use crate::provenance::{Conflict, ConflictKind, Op, Recorder};
use crate::ty::{StructTy, TableSpec, Ty, UnionTy};
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};

type TableKey = (Vec<Seg>, Key);
type ElemKey = (Vec<Seg>, Atom);

/// Semantic history kept whatever the provenance setting: which keys and
/// set elements were deleted, and by whom, so a later delete can tell a typo
/// from a redundant delete. Entries exist only for deleted or added keys.
#[derive(Debug, Clone, Default)]
pub struct History {
    deleted: BTreeMap<TableKey, u32>,
    added: BTreeMap<TableKey, u32>,
    removed: BTreeMap<ElemKey, u32>,
    added_elems: BTreeMap<ElemKey, u32>,
}

impl History {
    /// The mod that deleted `key` from the table at `table`, if it is still deleted.
    #[must_use]
    pub fn deleted_by(&self, table: &[Seg], key: &Key) -> Option<u32> {
        self.deleted.get(&(table.to_vec(), key.clone())).copied()
    }

    /// Takes over every entry of `other` (composed separately, for other
    /// documents).
    pub fn absorb(&mut self, other: Self) {
        self.deleted.extend(other.deleted);
        self.added.extend(other.added);
        self.removed.extend(other.removed);
        self.added_elems.extend(other.added_elems);
    }

    /// Drops every entry recorded in document `doc`, so a hot reload can
    /// recompose that document alone.
    pub fn forget_doc(&mut self, doc: &str) {
        let keep = |path: &[Seg]| !matches!(path.first(), Some(Seg::Doc(d)) if d == doc);
        self.deleted.retain(|(path, _), _| keep(path));
        self.added.retain(|(path, _), _| keep(path));
        self.removed.retain(|(path, _), _| keep(path));
        self.added_elems.retain(|(path, _), _| keep(path));
    }

    /// Number of entries (for overhead measurements).
    #[must_use]
    pub fn len(&self) -> usize {
        self.deleted.len() + self.added.len() + self.removed.len() + self.added_elems.len()
    }

    /// Whether nothing was recorded.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
}

/// Apply context for one mod.
pub struct ApplyCx<'p, 'c, R: Recorder> {
    /// Load position of the mod.
    pub mod_ix: u32,
    /// Capabilities the mod holds.
    pub caps: &'c BTreeSet<String>,
    /// Merged-directory file new records go to.
    pub home: Option<&'p str>,
    /// Semantic history.
    pub history: &'c mut History,
    /// Provenance recorder.
    pub rec: &'c mut R,
    /// Conflicts found by the semantic history.
    pub conflicts: &'c mut Vec<Conflict>,
    /// Current path (borrowed from the patch; never allocates per step).
    pub path: Vec<SegRef<'p>>,
}

impl<R: Recorder> ApplyCx<'_, '_, R> {
    fn record(&mut self, op: Op, value: Option<&Node>) {
        if R::ENABLED {
            self.rec.write(self.mod_ix, &self.path, op, value);
        }
    }

    fn conflict(&mut self, kind: ConflictKind, earlier: Option<u32>) {
        self.conflicts.push(Conflict {
            kind,
            path: owned_path(&self.path),
            earlier,
            later: self.mod_ix,
        });
    }
}

fn strip(ty: &Ty) -> &Ty {
    match ty {
        Ty::Nullable(inner) => inner,
        other => other,
    }
}

/// Restores into `new` every field a patch may not write, from its
/// counterpart in `old` (same field, same union variant, same table key) at
/// any depth, and checks that required ones are present. Patches never hold
/// such fields ([`writable_part`]), so a `$replace` keeps them on structs,
/// unions of the same variant, and tables (whole-replaced `Ty::List`s have no
/// item identity and drop old item extras instead). The undeclared fields a
/// root document kept ([`crate::ty::Extras`]) are such fields too.
pub(crate) fn carry(
    ty: &Ty,
    old: Option<&Node>,
    new: &mut Node,
    caps: &BTreeSet<String>,
) -> Result<()> {
    match (strip(ty), new) {
        (Ty::Struct(st), Node::Struct(fields)) => {
            carry_fields(st, None, struct_of(old), fields, caps)
        }
        (Ty::Union(u), Node::Struct(fields)) => {
            let Some(variant) = variant_of(u, fields) else {
                return Ok(());
            };
            let old = struct_of(old).filter(|m| m.get(&u.kind_field) == fields.get(&u.kind_field));
            carry_fields(variant, Some(&u.kind_field), old, fields, caps)
        }
        (Ty::Table(t), Node::Table(table)) => {
            let old = match old {
                Some(Node::Table(o)) => Some(o),
                _ => None,
            };
            for (key, row) in &mut table.rows {
                if let Some(row_ty) = t.row_ty(key) {
                    let before = old.and_then(|o| o.rows.get(key));
                    carry(row_ty, before, row, caps).map_err(|e| e.at(Seg::Key(key.clone())))?;
                }
            }
            Ok(())
        }
        _ => Ok(()),
    }
}

fn struct_of(n: Option<&Node>) -> Option<&BTreeMap<String, Node>> {
    match n {
        Some(Node::Struct(m)) => Some(m),
        _ => None,
    }
}

fn variant_of<'t>(u: &'t UnionTy, fields: &BTreeMap<String, Node>) -> Option<&'t StructTy> {
    match fields.get(&u.kind_field) {
        Some(Node::Prim(Value::String(tag))) => u.variants.get(tag),
        _ => None,
    }
}

/// [`carry`] for the fields of `st` (a union variant when `tag` names its
/// tag field).
fn carry_fields(
    st: &StructTy,
    tag: Option<&String>,
    old: Option<&BTreeMap<String, Node>>,
    fields: &mut BTreeMap<String, Node>,
    caps: &BTreeSet<String>,
) -> Result<()> {
    let undeclared = |name: &String| !st.fields.contains_key(name) && Some(name) != tag;
    for (name, kept) in old.into_iter().flatten().filter(|(n, _)| undeclared(n)) {
        fields.insert(name.clone(), kept.clone());
    }
    for (name, f) in &st.fields {
        let before = old.and_then(|m| m.get(name));
        if f.writable(caps) {
            if let Some(child) = fields.get_mut(name) {
                carry(&f.ty, before, child, caps).map_err(|e| e.at(Seg::Field(name.clone())))?;
            }
            continue;
        }
        match before {
            Some(v) => {
                fields.insert(name.clone(), v.clone());
            }
            None => {
                fields.remove(name);
                if let Some(default) = &f.default {
                    // A new value gets the declared default of a field no
                    // patch may write (the spec checked that it decodes).
                    let cx = crate::wire::Cx {
                        floats: crate::num::FloatPolicy::Allow {
                            width: crate::num::FloatWidth::F64,
                        },
                        mode: crate::wire::Mode::Base,
                        extras: crate::ty::Extras::Refuse,
                    };
                    let node = crate::wire::decode(&f.ty, default, &cx)
                        .map_err(|e| e.at(Seg::Field(name.clone())))?;
                    fields.insert(name.clone(), node);
                }
            }
        }
        if f.required && !fields.contains_key(name) {
            return Err(PatchErrorKind::MissingField(name.clone()).into());
        }
    }
    Ok(())
}

/// `n` without the fields a patch holding `caps` may not write, at any
/// depth (including inside `Ty::List` items).
pub(crate) fn writable_part(ty: &Ty, n: &Node, caps: &BTreeSet<String>) -> Node {
    let fields = |st: &StructTy, m: &BTreeMap<String, Node>, tag: Option<&String>| {
        let keep = |(k, v): (&String, &Node)| {
            if Some(k) == tag {
                return Some((k.clone(), v.clone()));
            }
            let f = st.fields.get(k)?;
            f.writable(caps)
                .then(|| (k.clone(), writable_part(&f.ty, v, caps)))
        };
        Node::Struct(m.iter().filter_map(keep).collect())
    };
    match (strip(ty), n) {
        (Ty::Struct(st), Node::Struct(m)) => fields(st, m, None),
        (Ty::Union(u), Node::Struct(m)) => match variant_of(u, m) {
            Some(variant) => fields(variant, m, Some(&u.kind_field)),
            None => n.clone(),
        },
        (Ty::List { item, .. }, Node::List(items)) => {
            Node::List(items.iter().map(|x| writable_part(item, x, caps)).collect())
        }
        (Ty::Table(t), Node::Table(table)) => {
            let mut out = table.clone();
            for (key, row) in &mut out.rows {
                if let Some(row_ty) = t.row_ty(key) {
                    *row = writable_part(row_ty, row, caps);
                }
            }
            Node::Table(out)
        }
        _ => n.clone(),
    }
}

/// Table bookkeeping for a whole replacement of `old` by `new`: every table
/// inside obeys its add/delete rules, and the keys it drops or adds enter
/// the history as if deleted or added, so a later delete of a dropped key
/// is a redundant delete rather than a typo.
fn replaced<R: Recorder>(
    ty: &Ty,
    old: &Node,
    new: &Node,
    here: &mut Vec<Seg>,
    cx: &mut ApplyCx<'_, '_, R>,
) -> Result<()> {
    match (strip(ty), old, new) {
        (Ty::Struct(st), Node::Struct(o), Node::Struct(n)) => replaced_fields(st, o, n, here, cx),
        (Ty::Union(u), Node::Struct(o), Node::Struct(n))
            if o.get(&u.kind_field) == n.get(&u.kind_field) =>
        {
            match variant_of(u, n) {
                Some(variant) => replaced_fields(variant, o, n, here, cx),
                None => Ok(()),
            }
        }
        (Ty::Table(t), Node::Table(o), Node::Table(n)) => {
            let dropped: Vec<&Key> = o.rows.keys().filter(|k| !n.rows.contains_key(*k)).collect();
            let added: Vec<&Key> = n.rows.keys().filter(|k| !o.rows.contains_key(*k)).collect();
            if (!dropped.is_empty() && !t.delete) || (!added.is_empty() && !t.add) {
                return Err(PatchErrorKind::ForbiddenResize.into());
            }
            for key in dropped {
                let k = (here.clone(), key.clone());
                cx.history.added.remove(&k);
                cx.history.deleted.insert(k, cx.mod_ix);
            }
            for key in added {
                let k = (here.clone(), key.clone());
                cx.history.deleted.remove(&k);
                cx.history.added.insert(k, cx.mod_ix);
            }
            for (key, row) in &n.rows {
                if let (Some(before), Some(row_ty)) = (o.rows.get(key), t.row_ty(key)) {
                    here.push(Seg::Key(key.clone()));
                    let res = replaced(row_ty, before, row, here, cx);
                    here.pop();
                    res.map_err(|e| e.at(Seg::Key(key.clone())))?;
                }
            }
            Ok(())
        }
        _ => Ok(()),
    }
}

fn replaced_fields<R: Recorder>(
    st: &StructTy,
    o: &BTreeMap<String, Node>,
    n: &BTreeMap<String, Node>,
    here: &mut Vec<Seg>,
    cx: &mut ApplyCx<'_, '_, R>,
) -> Result<()> {
    for (name, f) in &st.fields {
        if let (Some(before), Some(after)) = (o.get(name), n.get(name)) {
            here.push(Seg::Field(name.clone()));
            let res = replaced(&f.ty, before, after, here, cx);
            here.pop();
            res.map_err(|e| e.at(Seg::Field(name.clone())))?;
        }
    }
    Ok(())
}

/// Applies `p` to `node` of type `ty`.
///
/// # Errors
///
/// The first base-dependent violation, at its path. A failed apply may leave
/// `node` partly patched; composition works on a copy.
pub fn apply<'p, R: Recorder>(
    ty: &Ty,
    node: &mut Node,
    p: &'p Patch,
    cx: &mut ApplyCx<'p, '_, R>,
) -> Result<()> {
    match p {
        Patch::Set(n) => {
            *node = n.clone();
            cx.record(Op::Set, Some(n));
            Ok(())
        }
        Patch::Replace(n) => {
            let mut new = n.clone();
            carry(ty, Some(node), &mut new, cx.caps)?;
            replaced(ty, node, &new, &mut owned_path(&cx.path), cx)?;
            *node = new;
            if R::ENABLED {
                cx.record(Op::Replace, Some(&*node));
            }
            Ok(())
        }
        Patch::Unset => Err(PatchErrorKind::BadDirectiveValue("$unset").into()),
        Patch::Fields(m) => apply_fields(strip(ty), node, m, cx),
        Patch::SetOps { add, remove } => apply_set(node, add, remove, cx),
        Patch::Cells(cells) => apply_cells(node, cells, cx),
        Patch::Table(tp) => match strip(ty) {
            Ty::Table(t) => apply_table(t, node, tp, cx),
            _ => Err(PatchErrorKind::SparseOnAbsent.into()),
        },
    }
}

fn apply_fields<'p, R: Recorder>(
    ty: &Ty,
    node: &mut Node,
    m: &'p BTreeMap<String, Patch>,
    cx: &mut ApplyCx<'p, '_, R>,
) -> Result<()> {
    let Node::Struct(map) = node else {
        return Err(PatchErrorKind::SparseOnAbsent.into());
    };
    let variant = match ty {
        Ty::Struct(st) => st,
        Ty::Union(u) => {
            let tag = match map.get(&u.kind_field) {
                Some(Node::Prim(Value::String(s))) => s,
                _ => return Err(PatchErrorKind::MissingField(u.kind_field.clone()).into()),
            };
            u.variants
                .get(tag)
                .ok_or_else(|| PatchErrorKind::UnknownVariant(tag.clone()))?
        }
        _ => return Err(PatchErrorKind::SparseOnAbsent.into()),
    };
    for (k, sub) in m {
        let Some(f) = variant.fields.get(k) else {
            return Err(match ty {
                Ty::Union(_) => PatchErrorKind::FieldNotInVariant(k.clone()),
                _ => PatchErrorKind::UnknownField(k.clone()),
            }
            .into());
        };
        cx.path.push(SegRef::Field(k));
        let res = if matches!(sub, Patch::Unset) {
            map.remove(k);
            cx.record(Op::Unset, None);
            Ok(())
        } else if let Some(child) = map.get_mut(k) {
            apply(&f.ty, child, sub, cx)
        } else {
            match sub {
                Patch::Set(n) => {
                    map.insert(k.clone(), n.clone());
                    cx.record(Op::Set, Some(n));
                    Ok(())
                }
                Patch::Replace(n) => {
                    let mut new = n.clone();
                    let res = carry(&f.ty, None, &mut new, cx.caps);
                    if res.is_ok() {
                        if R::ENABLED {
                            cx.record(Op::Replace, Some(&new));
                        }
                        map.insert(k.clone(), new);
                    }
                    res
                }
                _ => Err(PatchErrorKind::SparseOnAbsent.into()),
            }
        };
        cx.path.pop();
        res.map_err(|e| e.at(Seg::Field(k.clone())))?;
    }
    Ok(())
}

fn apply_set<'p, R: Recorder>(
    node: &mut Node,
    add: &'p BTreeSet<Atom>,
    remove: &'p BTreeSet<Atom>,
    cx: &mut ApplyCx<'p, '_, R>,
) -> Result<()> {
    let Node::Set(set) = node else {
        return Err(PatchErrorKind::SparseOnAbsent.into());
    };
    let here = owned_path(&cx.path);
    for atom in remove {
        let k = (here.clone(), atom.clone());
        cx.path.push(SegRef::Elem(atom));
        if set.remove(atom) {
            cx.history.added_elems.remove(&k);
            cx.history.removed.insert(k, cx.mod_ix);
            cx.record(Op::ElemRemove, None);
        } else if let Some(&by) = cx.history.removed.get(&k) {
            cx.conflict(ConflictKind::RedundantDelete, Some(by));
        } else {
            cx.path.pop();
            return Err(
                PatchError::new(PatchErrorKind::UnknownSetElement).at(Seg::Elem(atom.clone()))
            );
        }
        cx.path.pop();
    }
    for atom in add {
        let k = (here.clone(), atom.clone());
        cx.path.push(SegRef::Elem(atom));
        if set.insert(atom.clone()) {
            cx.history.removed.remove(&k);
            cx.history.added_elems.insert(k, cx.mod_ix);
            cx.record(Op::ElemAdd, None);
        } else {
            let by = cx.history.added_elems.get(&k).copied();
            cx.conflict(ConflictKind::RedundantIdenticalWrite, by);
            // Still a write: a later unrelated removal makes the outcome
            // depend on load order, and the ledger must see both.
            cx.record(Op::ElemAdd, None);
        }
        cx.path.pop();
    }
    Ok(())
}

fn apply_cells<R: Recorder>(
    node: &mut Node,
    cells: &BTreeMap<(u32, u32), Value>,
    cx: &mut ApplyCx<'_, '_, R>,
) -> Result<()> {
    let Node::Grid(rows) = node else {
        return Err(PatchErrorKind::SparseOnAbsent.into());
    };
    for &(r, c) in cells.keys() {
        if rows
            .get(r as usize)
            .is_none_or(|row| row.len() <= c as usize)
        {
            return Err(PatchError::new(PatchErrorKind::CellOutOfBounds).at(Seg::Cell(r, c)));
        }
    }
    for (&(r, c), v) in cells {
        rows[r as usize][c as usize] = v.clone();
        if R::ENABLED {
            cx.path.push(SegRef::Cell(r, c));
            cx.record(Op::Cell, Some(&Node::Prim(v.clone())));
            cx.path.pop();
        }
    }
    Ok(())
}

/// Applies a table patch: edits, then deletes, then additions.
///
/// # Errors
///
/// Unknown keys, deleted-record edits, typo deletes, existing adds, and
/// dense-order violations.
pub fn apply_table<'p, R: Recorder>(
    t: &TableSpec,
    node: &mut Node,
    tp: &'p TablePatch,
    cx: &mut ApplyCx<'p, '_, R>,
) -> Result<()> {
    let Node::Table(table) = node else {
        return Err(PatchErrorKind::SparseOnAbsent.into());
    };
    // A merged-directory home belongs to the directory's own table, never to
    // tables nested in its records.
    let home = cx.home.take();
    for (key, p) in &tp.edits {
        let at = |e: PatchError| e.at(Seg::Key(key.clone()));
        let Some(row) = table.rows.get_mut(key) else {
            let here = owned_path(&cx.path);
            let kind = match cx.history.deleted.get(&(here, key.clone())) {
                Some(&by) => PatchErrorKind::EditOfDeletedRecord { deleted_by: by },
                None => PatchErrorKind::UnknownKey,
            };
            return Err(at(kind.into()));
        };
        let row_ty = t
            .row_ty(key)
            .ok_or_else(|| at(PatchErrorKind::NoSuchSlot.into()))?;
        cx.path.push(SegRef::Key(key));
        let res = apply(row_ty, row, p, cx);
        cx.path.pop();
        res.map_err(at)?;
    }
    if !tp.delete.is_empty() {
        let here = owned_path(&cx.path);
        if t.dense() {
            let present: Vec<i64> = tp
                .delete
                .iter()
                .filter(|k| table.rows.contains_key(*k))
                .filter_map(Key::as_int)
                .collect();
            let len = i64::try_from(table.rows.len()).unwrap_or(i64::MAX);
            let tail = len - i64::try_from(present.len()).unwrap_or(0);
            if !present.iter().copied().eq(tail..len) {
                return Err(
                    PatchError::new(PatchErrorKind::DenseTail).at(Seg::Directive("$delete"))
                );
            }
        }
        for key in &tp.delete {
            let k = (here.clone(), key.clone());
            cx.path.push(SegRef::Key(key));
            if table.remove(key).is_some() {
                cx.history.added.remove(&k);
                cx.history.deleted.insert(k, cx.mod_ix);
                cx.record(Op::Delete, None);
            } else if let Some(&by) = cx.history.deleted.get(&k) {
                cx.conflict(ConflictKind::RedundantDelete, Some(by));
            } else {
                cx.path.pop();
                return Err(PatchError::new(PatchErrorKind::UnknownDeleteKey)
                    .at(Seg::Key(key.clone()))
                    .at(Seg::Directive("$delete")));
            }
            cx.path.pop();
        }
    }
    if !tp.add.is_empty() {
        let here = owned_path(&cx.path);
        if t.dense() {
            let first = i64::try_from(table.rows.len()).unwrap_or(i64::MAX);
            for (next, key) in (first..).zip(tp.add.keys()) {
                if key.as_int() != Some(next) {
                    return Err(PatchError::new(PatchErrorKind::DenseGap).at(Seg::Key(key.clone())));
                }
            }
        }
        for (key, n) in &tp.add {
            let k = (here.clone(), key.clone());
            let at = |e: PatchError| e.at(Seg::Key(key.clone())).at(Seg::Directive("$add"));
            if table.rows.contains_key(key) {
                let added_by = cx.history.added.get(&k).copied();
                return Err(at(PatchErrorKind::AddExisting { added_by }.into()));
            }
            let row_ty = t
                .row_ty(key)
                .ok_or_else(|| at(PatchErrorKind::NoSuchSlot.into()))?;
            let mut new = n.clone();
            carry(row_ty, None, &mut new, cx.caps).map_err(at)?;
            cx.path.push(SegRef::Key(key));
            if R::ENABLED {
                cx.record(Op::Add, Some(&new));
            }
            cx.path.pop();
            table.insert_added(key.clone(), new, home);
            cx.history.deleted.remove(&k);
            cx.history.added.insert(k, cx.mod_ix);
        }
    }
    Ok(())
}
