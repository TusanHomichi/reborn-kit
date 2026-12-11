//! Hot reload: one changed file recomposes only the document it belongs to.
//!
//! The changed file is read and parsed again; every other file keeps its
//! parsed value, so a reload costs one parse plus one document's
//! composition. A reload that fails (bad JSON, a broken patch, a refused
//! conflict or a constraint) changes nothing and reports why.

use super::doc::PatchFile;
use super::{Content, unknown_one};
use crate::content::PATCHES_DIR;
use crate::manifest::PackId;
use crate::report::{KitPackError, KitPackErrorKind, Report};
use crate::source::{RelPath, read_json};
use kit_diag::SourceMap;

/// What a reload did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Reloaded {
    /// The document was recomposed.
    Recomposed(String),
    /// The document is lazy and not yet requested; its next request uses
    /// the new file.
    Pending(String),
    /// The file is not a document or patch (an asset, an extra file).
    NotADocument,
}

impl Content {
    /// Reloads `path` of pack `pack` after it changed on disk.
    ///
    /// # Errors
    ///
    /// The pack or document is unknown, or the new content fails; the
    /// previous content stays mounted.
    pub fn reload(
        &mut self,
        pack: &PackId,
        path: &RelPath,
        sources: &mut SourceMap,
    ) -> Result<Reloaded, Report> {
        let fail = |e: KitPackError| Report {
            errors: vec![e.in_pack(pack)],
        };
        let Some(layer) = self.layers.iter().position(|l| &l.id == pack) else {
            return Err(fail(unknown_one(pack.as_str())));
        };
        let (target, is_patch) = if layer == 0 {
            (path.clone(), false)
        } else {
            match path.strip_dir(PATCHES_DIR) {
                Some(target) => (target, true),
                None => return Ok(Reloaded::NotADocument),
            }
        };
        let Some(owner) = self.spec.owner(&target) else {
            if is_patch {
                return Err(fail(
                    KitPackErrorKind::UnknownPatchTarget { path: target }.into(),
                ));
            }
            return Ok(Reloaded::NotADocument);
        };
        let (doc, member) = (owner.doc, owner.member);
        let Some(previous) = self.docs.get(&doc).cloned() else {
            return Err(fail(unknown_one(&doc)));
        };
        let mut state = previous.clone();
        if is_patch {
            let source = self.layers[layer].source.clone();
            let (file, node) = read_json(sources, source.as_ref(), path)
                .map_err(|e| fail(KitPackError::file(e)))?;
            state.layer_mut(layer).files.insert(
                member,
                PatchFile {
                    file,
                    value: node.to_value(),
                },
            );
        } else {
            let Some(base) = state.base.get_mut(&member) else {
                return Err(fail(unknown_one(&doc)));
            };
            base.value = None;
            base.file = None;
        }
        let was_composed = state.composed.take().is_some();
        if !was_composed {
            self.docs.insert(doc.clone(), state);
            return Ok(Reloaded::Pending(doc));
        }
        let snapshot = (
            self.history.clone(),
            self.ledger.clone(),
            self.conflicts.clone(),
        );
        self.docs.insert(doc.clone(), state);
        let mut result = self.compose_doc(&doc, sources);
        if result.is_ok() && self.spec.eager.docs.contains_key(&previous.spec) {
            // An eager table changed: the post-merge pass and every
            // composed document referencing into it see it again.
            let mut errors = self.constraints(sources);
            errors.extend(self.composed_refs(sources));
            if !errors.is_empty() {
                result = Err(Report { errors });
            }
        }
        match result {
            Ok(()) => Ok(Reloaded::Recomposed(doc)),
            Err(report) => {
                self.docs.insert(doc, previous);
                (self.history, self.ledger, self.conflicts) = snapshot;
                Err(report)
            }
        }
    }
}
