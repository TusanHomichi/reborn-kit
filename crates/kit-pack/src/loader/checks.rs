//! What the loader checks once documents composed: conflicts the policy
//! refuses, row counts, post-merge constraints and the game's rules over
//! the eager documents, and the references out of and rules over every
//! other document, each located in the file an author fixes and blamed on
//! the pack that wrote what failed.

use super::Content;
use super::doc::{DocComposed, DocState};
use super::locate::spell;
use super::rules::RuleCx;
use crate::compose::Pack;
use crate::constraints::{CheckCx, Violation, check_with, dangling_refs, row_counts};
use crate::content::Placement;
use crate::error::Seg;
use crate::key::Atom;
use crate::key::Key;
use crate::manifest::PackId;
use crate::node::Node;
use crate::provenance::{Conflict, Ledger, Op, Severity};
use crate::report::{KitPackError, KitPackErrorKind, locate, pointer_of};
use crate::ty::{Rows, Ty, named_tables};
use kit_diag::{Location, SourceMap};
use std::borrow::Cow;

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
            if let Some(node) = self.docs.get_mut(name).and_then(|d| d.composed.take_node()) {
                pack.docs.insert(name.clone(), node);
            }
        }
        let order = self.order();
        let members = |family: &str, key: &Key| self.has_member(family, key);
        let mut errors = Vec::new();
        check_with(
            &CheckCx {
                spec: &self.spec.eager,
                pack: &pack,
                history: &self.history,
                ledger: self.ledger.as_ref(),
                order: &order,
            },
            &members,
            |v, index| {
                errors.push(self.violation_error(v, index, None, self.ledger.as_ref(), sources))
            },
        );
        for (name, node) in pack.docs {
            if let Some(d) = self.docs.get_mut(&name) {
                d.composed = DocComposed::Node(node);
            }
        }
        for name in self.spec.eager.docs.keys() {
            if let Some((state, node)) = self
                .docs
                .get(name)
                .and_then(|s| Some((s, s.composed.as_node()?)))
            {
                errors.extend(self.rule_errors(name, state, node, self.ledger.as_ref(), sources));
            }
        }
        errors
    }

    /// Tables of document `name`, composed as `node` from `state` with
    /// writes in `ledger`, holding fewer or more rows than allowed.
    pub(super) fn row_count_errors(
        &self,
        name: &str,
        state: &DocState,
        node: &Node,
        ledger: Option<&Ledger>,
        sources: &SourceMap,
    ) -> Vec<KitPackError> {
        let Some(spec) = self.spec.pack.docs.get(&state.spec) else {
            return Vec::new();
        };
        row_counts(name, &spec.root, node)
            .into_iter()
            .map(|v| self.violation_error(v, None, Some(state), ledger, sources))
            .collect()
    }

    /// The game's rules over document `name`, composed as `node` from
    /// `state` with writes in `ledger`.
    fn rule_errors(
        &self,
        name: &str,
        state: &DocState,
        node: &Node,
        ledger: Option<&Ledger>,
        sources: &SourceMap,
    ) -> Vec<KitPackError> {
        if self.options.rules.is_empty() {
            return Vec::new();
        }
        let eager = |d: &str| {
            self.spec
                .eager
                .docs
                .contains_key(d)
                .then(|| self.docs.get(d)?.composed.as_node())
                .flatten()
        };
        let cx = RuleCx {
            doc: name,
            spec: &state.spec,
            node,
            eager: &eager,
        };
        self.options
            .rules
            .iter()
            .flat_map(|rule| rule.check(&cx))
            .map(|finding| {
                let mut at = vec![Seg::Doc(name.to_owned())];
                at.extend(finding.at);
                let v = Violation::Rule {
                    at,
                    message: finding.message,
                };
                self.violation_error(v, None, Some(state), ledger, sources)
            })
            .collect()
    }

    /// References out of document `name` (a lazy document or a family
    /// member, which the post-merge pass does not see), composed as `node`
    /// from `state` with writes in `ledger`, into the eager tables, and the
    /// game's rules over it. Eager documents are final after mount, so the
    /// check is exact; it waits until every eager document composed, as
    /// the post-merge pass does.
    pub(super) fn outgoing_checks(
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
        let docs = |d: &str| self.docs.get(d).and_then(|s| s.composed.as_node());
        let members = |family: &str, key: &Key| self.has_member(family, key);
        let mut errors: Vec<KitPackError> = dangling_refs(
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
        .map(|v| self.violation_error(v, None, Some(state), ledger, sources))
        .collect();
        errors.extend(self.rule_errors(name, state, node, ledger, sources));
        errors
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

    /// Recheck references and rules on reload after the eager tables change.
    pub(super) fn composed_checks(&self, sources: &SourceMap) -> Vec<KitPackError> {
        self.docs
            .iter()
            .filter(|(_, state)| {
                state.is_composed() && !self.spec.eager.docs.contains_key(&state.spec)
            })
            .flat_map(|(name, state)| {
                let spec = &self.spec.pack.docs[&state.spec];
                if self.options.rules.is_empty() && !ty_has_refs(&spec.root) {
                    return Vec::new();
                }
                let node = state.view(spec).expect("filtered composed document");
                self.outgoing_checks(name, state, &node, self.ledger.as_ref(), sources)
            })
            .collect()
    }

    /// A violation as a located error. A dangling reference whose target
    /// a pack deleted points at that pack. Counts and byte budgets track
    /// which pack changed the total. Other findings follow the writer at,
    /// above or below the path. Pass `state` when the document is still
    /// being composed and has yet to enter [`Content`].
    fn violation_error(
        &self,
        v: Violation,
        budget_index: Option<usize>,
        state: Option<&DocState>,
        ledger: Option<&Ledger>,
        sources: &SourceMap,
    ) -> KitPackError {
        let deleted_by = match &v {
            Violation::DanglingRef { deleted_by, .. } => {
                deleted_by.as_ref().and_then(|p| PackId::new(p).ok())
            }
            _ => None,
        };
        let mut path = blamed_path(&v);
        let writer = match &v {
            Violation::BudgetExceeded { total, max, .. } => budget_index
                .and_then(|index| self.budget_origin(index, *total, *max))
                .map(|(writer, at)| {
                    path = Some(at.to_vec());
                    writer
                }),
            // Rows a pack added or deleted change a count, not a field
            // another pack edited inside a row.
            Violation::RowCount { at, rows, min, .. } => {
                let prefer = if *rows < *min as usize {
                    Op::Delete
                } else {
                    Op::Add
                };
                ledger.and_then(|l| l.last_row_writer(at, prefer))
            }
            _ => path.as_deref().and_then(|p| ledger?.last_writer_within(p)),
        };
        let pack = deleted_by.or_else(|| self.writer(writer?).cloned());
        let state = state.or_else(|| match path.as_deref()?.first()? {
            Seg::Doc(doc) => self.docs.get(doc),
            _ => None,
        });
        let at = state.zip(path.as_deref()).and_then(|(state, path)| {
            self.locate_in(state, writer, ledger.is_some(), path, sources)
        });
        let error = KitPackError::new(KitPackErrorKind::Constraint(v), at);
        match pack {
            Some(p) => error.in_pack(&p),
            None => error,
        }
    }

    /// Where a path of the document composed from `state` is spelled:
    /// when provenance is on (`blamed_by_ledger`) and no overlay is
    /// blamed (`writer.is_none()`), in the root's base files alone so an
    /// unrelated overlay patch is not pointed at; otherwise in the patch
    /// of overlay `writer` (by position), else in a later-to-earlier
    /// patch, else in the root's base files; `None` when no file spells
    /// the whole path. Grid cells and set elements are spelled at their
    /// grid or set.
    fn locate_in(
        &self,
        state: &DocState,
        writer: Option<u32>,
        blamed_by_ledger: bool,
        path: &[Seg],
        sources: &SourceMap,
    ) -> Option<Location> {
        let root = &self.spec.pack.docs.get(&state.spec)?.root;
        let base_only = blamed_by_ledger && writer.is_none();
        let writer = writer.map(|w| w as usize + 1);
        let mut layers: Vec<_> = if base_only {
            Vec::new()
        } else {
            state.patches.iter().rev().collect()
        };
        layers.sort_by_key(|p| Some(p.layer) != writer);
        let patched = layers
            .into_iter()
            .flat_map(|p| p.files.values().map(|f| (f.file, Cow::Borrowed(&f.value))));
        let base = state
            .base
            .values()
            .filter_map(|b| Some((b.file?, b.value()?)));
        let cut = path
            .iter()
            .position(|s| matches!(s, Seg::Cell(..) | Seg::Elem(_)))
            .unwrap_or(path.len());
        let (file, pointer) = patched
            .chain(base)
            .find_map(|(file, value)| spell(root, &path[..cut], &value).map(|p| (file, p)))?;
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
                Some(d) => d.is_composed(),
                None => self.spec.docs.get(name).is_none_or(|e| !e.required),
            })
    }
}

fn ty_has_refs(ty: &Ty) -> bool {
    match ty {
        Ty::Ref { .. } => true,
        Ty::Bool
        | Ty::Int { .. }
        | Ty::Float { .. }
        | Ty::Str { .. }
        | Ty::Enum(_)
        | Ty::Ladder(_)
        | Ty::Any => false,
        Ty::Nullable(inner)
        | Ty::List { item: inner, .. }
        | Ty::Set(inner)
        | Ty::Grid { cell: inner, .. } => ty_has_refs(inner),
        Ty::Struct(st) => st.fields.values().any(|f| ty_has_refs(&f.ty)),
        Ty::Union(u) => u
            .variants
            .values()
            .any(|v| v.fields.values().any(|f| ty_has_refs(&f.ty))),
        Ty::Table(t) => match &t.rows {
            Rows::Uniform(row) => ty_has_refs(row),
            Rows::BySlot(classes) => classes.iter().any(|c| ty_has_refs(&c.row)),
        },
    }
}

/// The path a violation is about: where a reference was written, the
/// largest string already in the root for a budget overrun, the
/// table or the rule's finding.
fn blamed_path(v: &Violation) -> Option<Vec<Seg>> {
    match v {
        Violation::DanglingRef { at, key, .. } => Some(written_at(at, key)),
        Violation::BudgetExceeded { contributors, .. } => contributors
            .iter()
            .find(|c| c.writer.is_none())
            .or(contributors.first())
            .map(|c| c.at.clone()),
        Violation::RowCount { at, .. } | Violation::Rule { at, .. } => Some(at.clone()),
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
