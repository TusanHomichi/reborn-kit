//! What the loader checks once documents composed: conflicts the policy
//! refuses and post-merge constraints, each located in the file an author
//! fixes.

use super::Content;
use super::doc::{DocState, LayerPatch};
use super::locate::spell;
use crate::compose::Pack;
use crate::constraints::{CheckCx, Violation, check as check_constraints};
use crate::error::Seg;
use crate::manifest::PackId;
use crate::provenance::{Conflict, Severity};
use crate::report::{KitPackError, KitPackErrorKind, locate, pointer_of};
use kit_diag::{Location, SourceMap};

impl Content {
    /// Conflicts the policy refuses, located in the later pack's patch.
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
                let file = state
                    .patches
                    .iter()
                    .find(|p| p.layer == layer)
                    .and_then(|p| p.files.values().next());
                let at = file.map(|f| locate(sources, f.file, pointer_of(&c.path)));
                let kind = KitPackErrorKind::Conflict {
                    kind: c.kind,
                    earlier: c.earlier.and_then(|e| self.writer(e)).cloned(),
                    later: self.layers[layer].id.clone(),
                };
                KitPackError::new(kind, at).in_pack(&self.layers[layer].id)
            })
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
        let order: Vec<String> = self.layers[1..]
            .iter()
            .map(|l| l.id.as_str().to_owned())
            .collect();
        let violations = check_constraints(&CheckCx {
            spec: &self.spec.eager,
            pack: &pack,
            history: &self.history,
            ledger: self.ledger.as_ref(),
            order: &order,
        });
        for (name, node) in pack.docs {
            if let Some(d) = self.docs.get_mut(&name) {
                d.composed = Some(node);
            }
        }
        violations
            .into_iter()
            .map(|v| {
                let pack = match &v {
                    Violation::DanglingRef { deleted_by, .. } => deleted_by.as_ref(),
                    Violation::BudgetExceeded { contributors, .. } => {
                        contributors.iter().find_map(|c| c.writer.as_ref())
                    }
                };
                let pack = pack.and_then(|p| PackId::new(p).ok());
                let at = match &v {
                    Violation::DanglingRef { at, .. } => self.locate_path(at, sources),
                    Violation::BudgetExceeded { .. } => None,
                };
                let error = KitPackError::new(KitPackErrorKind::Constraint(v), at);
                match pack {
                    Some(p) => error.in_pack(&p),
                    None => error,
                }
            })
            .collect()
    }

    /// Where a composed-document path is spelled: in the patch of the pack
    /// that last wrote it, else in a later-to-earlier patch, else in the
    /// root's base files; `None` when no file spells the whole path.
    fn locate_path(&self, path: &[Seg], sources: &SourceMap) -> Option<Location> {
        let Some(Seg::Doc(doc)) = path.first() else {
            return None;
        };
        let state = self.docs.get(doc)?;
        let root = &self.spec.pack.docs.get(&state.spec)?.root;
        let writer = self
            .ledger
            .as_ref()
            .and_then(|l| l.last_writer(path))
            .map(|w| w as usize + 1);
        let mut layers: Vec<&LayerPatch> = state.patches.iter().rev().collect();
        layers.sort_by_key(|p| Some(p.layer) != writer);
        let patched = layers
            .into_iter()
            .flat_map(|p| p.files.values().map(|f| (f.file, &f.value)));
        let base = state
            .base
            .values()
            .filter_map(|b| Some((b.file?, b.value.as_ref()?)));
        let (file, pointer) = patched
            .chain(base)
            .find_map(|(file, value)| spell(root, path, value).map(|p| (file, p)))?;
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
