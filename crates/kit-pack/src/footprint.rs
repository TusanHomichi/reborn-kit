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
//! composed. Refuse that kind only after composing.
//!
//! A record or set element counts as present when no earlier write
//! decided it (the base alone does), or when the latest earlier write was
//! at exactly its path and proved it exists. Adding a record or set
//! element counts, as does replacing the record itself. Setting a field
//! inside the record writes only the descendant path. Record removals
//! of elements known to be present. After an earlier removal or a whole
//! replacement above this path, only composition can say whether the
//! element is still there. Shorthand expansions are
//! left out too (the loader expands them against the record).
//!
//! The same presence rule finds one error before the base is read: adding
//! a record that an earlier pack added (and nothing removed since) fails
//! with [`PatchErrorKind::AddExisting`] whatever the base holds, ordered
//! or not, identical or not. [`record_doc`] returns those errors.
//!
//! [`ConflictKind::RedundantIdenticalWrite`]: crate::provenance::ConflictKind::RedundantIdenticalWrite

use crate::apply::writable_part;
use crate::compose::DocPatch;
use crate::error::{PatchError, PatchErrorKind, Seg, SegRef, owned_path};
use crate::node::Node;
use crate::patch::{Patch, TablePatch};
use crate::provenance::{Ledger, Op, Recorder};
use crate::ty::{DocSpec, TableSpec, Ty};
use std::collections::BTreeSet;

/// Records into `ledger` every write the mod at load position `mod_ix`
/// makes to document `doc` through `patch`, whatever the base holds (see
/// the module notes for what is left out), and returns the errors its
/// composition certainly raises: additions of records an earlier pack
/// added, each at the path composition reports (inside the document,
/// under the merged-directory file that spells it).
pub fn record_doc(
    spec: &DocSpec,
    doc: &str,
    patch: &DocPatch,
    mod_ix: u32,
    ledger: &mut Ledger,
) -> Vec<PatchError> {
    let none = BTreeSet::new();
    let mut walk = Walk {
        ledger,
        mod_ix,
        path: vec![SegRef::Doc(doc)],
        none: &none,
        errors: Vec::new(),
    };
    match (patch, &spec.root) {
        (DocPatch::File(p), root) => walk.patch(root, p),
        (DocPatch::Dir(files), Ty::Table(t)) => {
            for (file, tp) in files {
                let from = walk.errors.len();
                walk.table(t, tp);
                for e in &mut walk.errors[from..] {
                    e.path.insert(0, Seg::File(file.clone()));
                }
            }
        }
        (DocPatch::Dir(_), _) => {}
    }
    walk.errors
}

struct Walk<'p, 'l> {
    ledger: &'l mut Ledger,
    mod_ix: u32,
    path: Vec<SegRef<'p>>,
    /// No capabilities: the part of a value every pack may write.
    none: &'l BTreeSet<String>,
    /// Errors composition certainly raises.
    errors: Vec<PatchError>,
}

impl<'p> Walk<'p, '_> {
    fn write(&mut self, op: Op, value: Option<&Node>) {
        self.ledger.write(self.mod_ix, &self.path, op, value);
    }

    /// Whether the record or element at the current path is present as
    /// far as the base alone decides: no earlier write here or above, or
    /// the latest one at or above this path wrote it directly and proved it
    /// exists (see the module notes). A removal
    /// of something absent fails or is a redundant delete when composed,
    /// never a write.
    fn present(&self) -> bool {
        match self.ledger.decided(&owned_path(&self.path)) {
            None => true,
            Some((exact, rec)) => exact && proves_presence(rec.op),
        }
    }

    /// The pack that added the record at the current path, when that
    /// addition is the latest write deciding it: adding it again fails.
    fn added_by(&self) -> Option<u32> {
        match self.ledger.decided(&owned_path(&self.path)) {
            Some((true, rec)) if rec.op == Op::Add => Some(rec.mod_ix),
            _ => None,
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
                    let field = match ty.unwrap_nullable() {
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
                if let Ty::Table(t) = ty.unwrap_nullable() {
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
                if let Some(by) = self.added_by() {
                    let kind = PatchErrorKind::AddExisting { added_by: Some(by) };
                    let mut at: Vec<Seg> = owned_path(&self.path[1..]);
                    at.insert(at.len() - 1, Seg::Directive("$add"));
                    self.errors.push(PatchError { path: at, kind });
                }
                let part = writable_part(row_ty, row, self.none);
                self.write(Op::Add, Some(&part));
                self.path.pop();
            }
        }
    }
}

/// Whether a write at exactly a record's or element's path shows it
/// exists afterwards: an addition creates it, and an edit or a whole
/// replacement of it fails when it is absent.
const fn proves_presence(op: Op) -> bool {
    matches!(op, Op::Add | Op::ElemAdd | Op::Replace | Op::Set)
}
