//! What the loader checks once documents composed: conflicts the policy
//! refuses, post-merge constraints over the eager documents, and the
//! references out of every other document into them, each located in the
//! file an author fixes.

use super::Content;
use super::doc::DocState;
use super::locate::spell;
use crate::compose::Pack;
use crate::constraints::{CheckCx, Violation, check_with, dangling_refs};
use crate::content::Placement;
use crate::error::Seg;
use crate::key::Atom;
use crate::key::Key;
use crate::manifest::PackId;
use crate::node::Node;
use crate::provenance::{Conflict, Ledger, Severity};
use crate::report::{KitPackError, KitPackErrorKind, locate, pointer_of};
use crate::ty::named_tables;
use kit_diag::{Location, SourceMap};

impl Content {
    /// Conflicts the policy refuses, located in the later pack's file that
    /// spells the conflicting path.
    pub(super) fn refused(
        &self,
        state: &DocState,
        conflicts: &[Conflict],
        sources: &SourceMap,
    ) -> Vec<KitPackError> {
        conflicts
            .iter()
            .filter(|c| self.options.policy.severity(c.kind) == Severity::Error)
            .map(|c| {
                let layer = c.later as usize + 1;
                let at = self.locate_write(state, layer, &c.path, sources);
                let kind = KitPackErrorKind::Conflict {
                    kind: c.kind,
                    earlier: c.earlier.and_then(|e| self.writer(e)).cloned(),
                    later: self.layers[layer].id.clone(),
                };
                KitPackError::new(kind, at).in_pack(&self.layers[layer].id)
            })
            .collect()
    }

    /// Where layer `layer` spells a write at `path`: the file of its patch
    /// (a merged directory has several) that holds the path, else its first
    /// file. Grid cells and set elements locate to their grid or set.
    fn locate_write(
        &self,
        state: &DocState,
        layer: usize,
        path: &[Seg],
        sources: &SourceMap,
    ) -> Option<Location> {
        let patch = state.patches.iter().find(|p| p.layer == layer)?;
        let cut = path
            .iter()
            .position(|s| matches!(s, Seg::Cell(..) | Seg::Elem(_)))
            .unwrap_or(path.len());
        let root = self.spec.pack.docs.get(&state.spec).map(|d| &d.root);
        let spelled = root.and_then(|root| {
            patch
                .files
                .values()
                .find_map(|f| spell(root, &path[..cut], &f.value).map(|p| (f.file, p)))
        });
        let (file, pointer) =
            spelled.or_else(|| Some((patch.files.values().next()?.file, pointer_of(path))))?;
        Some(locate(sources, file, pointer))
    }

    /// Mod ids by overlay position.
    fn order(&self) -> Vec<String> {
        self.layers[1..]
            .iter()
            .map(|l| l.id.as_str().to_owned())
            .collect()
    }

    /// Post-merge constraints over the eager documents; call only when
    /// [`Self::merged`].
    pub(crate) fn constraints(&mut self, sources: &SourceMap) -> Vec<KitPackError> {
        let mut pack = Pack::default();
        for name in self.spec.eager.docs.keys() {
            if let Some(node) = self.docs.get_mut(name).and_then(|d| d.composed.take()) {
                pack.docs.insert(name.clone(), node);
            }
        }
        let order = self.order();
        let members = |family: &str, key: &Key| self.has_member(family, key);
        let violations = check_with(
            &CheckCx {
                spec: &self.spec.eager,
                pack: &pack,
                history: &self.history,
                ledger: self.ledger.as_ref(),
                order: &order,
            },
            &members,
        );
        for (name, node) in pack.docs {
            if let Some(d) = self.docs.get_mut(&name) {
                d.composed = Some(node);
            }
        }
        violations
            .into_iter()
            .map(|v| {
                let state = match &v {
                    Violation::DanglingRef { at, .. } => match at.first() {
                        Some(Seg::Doc(doc)) => self.docs.get(doc),
                        _ => None,
                    },
                    Violation::BudgetExceeded { .. } => None,
                };
                self.violation_error(v, state, self.ledger.as_ref(), sources)
            })
            .collect()
    }

    /// References out of document `name` (a lazy document or a family
    /// member, which the post-merge pass does not see), composed as `node`
    /// from `state` with writes in `ledger`, into the eager tables. Eager
    /// documents are final after mount, so the check is exact; it waits
    /// until every eager document composed, as the post-merge pass does.
    pub(super) fn outgoing_refs(
        &self,
        name: &str,
        state: &DocState,
        node: &Node,
        ledger: Option<&Ledger>,
        sources: &SourceMap,
    ) -> Vec<KitPackError> {
        if self.spec.eager.docs.contains_key(&state.spec) || !self.merged() {
            return Vec::new();
        }
        let Some(spec) = self.spec.pack.docs.get(&state.spec) else {
            return Vec::new();
        };
        let named = named_tables(&self.spec.eager);
        let order = self.order();
        let docs = |d: &str| self.docs.get(d).and_then(|s| s.composed.as_ref());
        let members = |family: &str, key: &Key| self.has_member(family, key);
        dangling_refs(
            &named,
            &members,
            name,
            &spec.root,
            node,
            &docs,
            &self.history,
            &order,
        )
        .into_iter()
        .map(|v| self.violation_error(v, Some(state), ledger, sources))
        .collect()
    }

    /// Whether family `family` has the member a reference spells `key` (its
    /// file stem), read from the files mounted (root members and members
    /// overlays added), never by composing one; `None` when `family` is no
    /// family.
    fn has_member(&self, family: &str, key: &Key) -> Option<bool> {
        let Placement::EachFile { dir, ext, .. } = &self.spec.docs.get(family)?.placement else {
            return None;
        };
        let [Atom::Str(stem)] = key.0.as_slice() else {
            return Some(false);
        };
        // Placements never overlap, so the file has no other owner.
        Some(self.docs.contains_key(&format!("{dir}/{stem}.{ext}")))
    }

    /// [`Self::outgoing_refs`] of every document composed so far that the
    /// post-merge pass does not see (a family loaded eagerly composes at
    /// mount, possibly before the tables it references).
    pub(super) fn composed_refs(&self, sources: &SourceMap) -> Vec<KitPackError> {
        self.docs
            .iter()
            .filter_map(|(name, state)| Some((name, state, state.composed.as_ref()?)))
            .flat_map(|(name, state, node)| {
                self.outgoing_refs(name, state, node, self.ledger.as_ref(), sources)
            })
            .collect()
    }

    /// A violation as a located error, blamed on the pack that deleted the
    /// target or, failing that, on the pack that wrote the reference.
    fn violation_error(
        &self,
        v: Violation,
        state: Option<&DocState>,
        ledger: Option<&Ledger>,
        sources: &SourceMap,
    ) -> KitPackError {
        let pack = match &v {
            Violation::DanglingRef {
                deleted_by,
                at,
                key,
                ..
            } => deleted_by
                .as_ref()
                .and_then(|p| PackId::new(p).ok())
                .or_else(|| {
                    let writer = ledger?.last_writer(&written_at(at, key))?;
                    self.writer(writer).cloned()
                }),
            Violation::BudgetExceeded { contributors, .. } => contributors
                .iter()
                .find_map(|c| c.writer.as_ref())
                .and_then(|p| PackId::new(p).ok()),
        };
        let at = match (&v, state) {
            (Violation::DanglingRef { at, key, .. }, Some(state)) => {
                self.locate_in(state, ledger, &written_at(at, key), sources)
            }
            _ => None,
        };
        let error = KitPackError::new(KitPackErrorKind::Constraint(v), at);
        match pack {
            Some(p) => error.in_pack(&p),
            None => error,
        }
    }

    /// Where a path of the document composed from `state` is spelled: in
    /// the patch of the pack that last wrote it (per `ledger`), else in a
    /// later-to-earlier patch, else in the root's base files; `None` when
    /// no file spells the whole path. Grid cells and set elements are
    /// spelled at their grid or set.
    fn locate_in(
        &self,
        state: &DocState,
        ledger: Option<&Ledger>,
        path: &[Seg],
        sources: &SourceMap,
    ) -> Option<Location> {
        let root = &self.spec.pack.docs.get(&state.spec)?.root;
        let writer = ledger
            .and_then(|l| l.last_writer(path))
            .map(|w| w as usize + 1);
        let mut layers: Vec<_> = state.patches.iter().rev().collect();
        layers.sort_by_key(|p| Some(p.layer) != writer);
        let patched = layers
            .into_iter()
            .flat_map(|p| p.files.values().map(|f| (f.file, &f.value)));
        let base = state
            .base
            .values()
            .filter_map(|b| Some((b.file?, b.value.as_ref()?)));
        let cut = path
            .iter()
            .position(|s| matches!(s, Seg::Cell(..) | Seg::Elem(_)))
            .unwrap_or(path.len());
        let (file, pointer) = patched
            .chain(base)
            .find_map(|(file, value)| spell(root, &path[..cut], value).map(|p| (file, p)))?;
        Some(locate(sources, file, pointer))
    }

    /// Whether every eager document composed: post-merge constraints read
    /// the whole merged state, and a missing document would make every
    /// reference into it dangle.
    pub(super) fn merged(&self) -> bool {
        self.spec
            .eager
            .docs
            .keys()
            .all(|name| match self.docs.get(name) {
                Some(d) => d.composed.is_some(),
                None => self.spec.docs.get(name).is_none_or(|e| !e.required),
            })
    }
}

/// The path a reference at `at` to `key` was written at: a set holds its
/// references as elements, each added by its own write, so a one-atom key
/// names its element under `at`. A scalar reference has no element writes
/// beneath it, so the extra segment finds the same writer there.
fn written_at(at: &[Seg], key: &Key) -> Vec<Seg> {
    let mut path = at.to_vec();
    if let [atom] = key.0.as_slice() {
        path.push(Seg::Elem(atom.clone()));
    }
    path
}
