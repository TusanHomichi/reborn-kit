//! The writes a parsed patch makes whatever its base holds.
//!
//! Composition records each write into the provenance [`Ledger`] as it
//! applies, and applying needs the base. A lazy document's base is read
//! only on its first request, but its patches are parsed at mount, and
//! most of what they write does not depend on the base: [`record_doc`]
//! replays those writes into a ledger, so conflicts between packs that do
//! not order each other are found when the game starts.
//!
//! **Sound, not complete.** Every write recorded here is one composition
//! records too (when it succeeds), at the same path with the same
//! operation, so every conflict found here is found by composition with
//! the same kind, with one exception: a whole replacement or a new record
//! is recorded by its always-writable part (composition restores read-only
//! and capability fields from the base), so two writes found identical
//! here ([`ConflictKind::RedundantIdenticalWrite`]) may differ once
//! composed. Refuse that kind only after composing. What depends on the
//! base is left out: removing a record or set element that an earlier pack
//! added, replaced or removed (composition decides whether it is still
//! there), and shorthand expansions (the loader expands them against the
//! record).
//!
//! [`ConflictKind::RedundantIdenticalWrite`]: crate::provenance::ConflictKind::RedundantIdenticalWrite

use crate::apply::writable_part;
use crate::compose::DocPatch;
use crate::error::{SegRef, owned_path};
use crate::node::Node;
use crate::patch::{Patch, TablePatch};
use crate::provenance::{Ledger, Op, Recorder};
use crate::ty::{DocSpec, TableSpec, Ty};
use std::collections::BTreeSet;

/// Records into `ledger` every write the mod at load position `mod_ix`
/// makes to document `doc` through `patch`, whatever the base holds (see
/// the module notes for what is left out).
pub fn record_doc(spec: &DocSpec, doc: &str, patch: &DocPatch, mod_ix: u32, ledger: &mut Ledger) {
    let none = BTreeSet::new();
    let mut walk = Walk {
        ledger,
        mod_ix,
        path: vec![SegRef::Doc(doc)],
        none: &none,
    };
    match (patch, &spec.root) {
        (DocPatch::File(p), root) => walk.patch(root, p),
        (DocPatch::Dir(files), Ty::Table(t)) => {
            for tp in files.values() {
                walk.table(t, tp);
            }
        }
        (DocPatch::Dir(_), _) => {}
    }
}

struct Walk<'p, 'l> {
    ledger: &'l mut Ledger,
    mod_ix: u32,
    path: Vec<SegRef<'p>>,
    /// No capabilities: the part of a value every pack may write.
    none: &'l BTreeSet<String>,
}

fn strip(ty: &Ty) -> &Ty {
    match ty {
        Ty::Nullable(inner) => inner,
        other => other,
    }
}

impl<'p> Walk<'p, '_> {
    fn write(&mut self, op: Op, value: Option<&Node>) {
        self.ledger.write(self.mod_ix, &self.path, op, value);
    }

    /// Whether the record or element at the current path is present as
    /// far as the base alone decides: no earlier write here or above, or
    /// an earlier pack added it. A removal of something absent fails or
    /// is a redundant delete when composed, never a write.
    fn present(&self) -> bool {
        match self.ledger.decided(&owned_path(&self.path)) {
            None => true,
            Some((exact, rec)) => exact && matches!(rec.op, Op::Add | Op::ElemAdd),
        }
    }

    fn patch(&mut self, ty: &Ty, p: &'p Patch) {
        match p {
            Patch::Set(n) => self.write(Op::Set, Some(n)),
            Patch::Replace(n) => {
                let part = writable_part(ty, n, self.none);
                self.write(Op::Replace, Some(&part));
            }
            Patch::Unset => self.write(Op::Unset, None),
            Patch::Fields(fields) => {
                for (name, sub) in fields {
                    let field = match strip(ty) {
                        Ty::Struct(st) => st.fields.get(name),
                        Ty::Union(u) => u.field(name),
                        _ => None,
                    };
                    if let Some(field) = field {
                        self.path.push(SegRef::Field(name));
                        self.patch(&field.ty, sub);
                        self.path.pop();
                    }
                }
            }
            Patch::SetOps { add, remove } => {
                for atom in remove {
                    self.path.push(SegRef::Elem(atom));
                    if self.present() {
                        self.write(Op::ElemRemove, None);
                    }
                    self.path.pop();
                }
                for atom in add {
                    self.path.push(SegRef::Elem(atom));
                    self.write(Op::ElemAdd, None);
                    self.path.pop();
                }
            }
            Patch::Cells(cells) => {
                for (&(r, c), v) in cells {
                    self.path.push(SegRef::Cell(r, c));
                    self.write(Op::Cell, Some(&Node::Prim(v.clone())));
                    self.path.pop();
                }
            }
            Patch::Table(tp) => {
                if let Ty::Table(t) = strip(ty) {
                    self.table(t, tp);
                }
            }
        }
    }

    /// Edits, then deletes, then additions, as composition applies them.
    fn table(&mut self, t: &TableSpec, tp: &'p TablePatch) {
        for (key, p) in &tp.edits {
            if let Some(row_ty) = t.row_ty(key) {
                self.path.push(SegRef::Key(key));
                self.patch(row_ty, p);
                self.path.pop();
            }
        }
        for key in &tp.delete {
            self.path.push(SegRef::Key(key));
            if self.present() {
                self.write(Op::Delete, None);
            }
            self.path.pop();
        }
        for (key, row) in &tp.add {
            if let Some(row_ty) = t.row_ty(key) {
                self.path.push(SegRef::Key(key));
                let part = writable_part(row_ty, row, self.none);
                self.write(Op::Add, Some(&part));
                self.path.pop();
            }
        }
    }
}
