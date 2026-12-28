//! Hot reload: one changed file recomposes only the document it belongs to.
//!
//! The changed file is read and parsed again; every other file keeps its
//! parsed value, so a reload costs one parse plus one document's
//! composition. A document not yet requested is checked as mount checks
//! it (shape, then conflicts that need no base) and composes on its next
//! request. A patch file that appears after mount joins its document (a
//! new member, for an open family) and its pack's file list. A reload that
//! fails (bad JSON, a broken patch, a refused conflict or a constraint)
//! changes nothing and reports why.

use super::doc::{BaseData, DocState, PatchFile};
use super::fingerprint::sha256_bytes;
use super::{Content, PackFile, unknown_one};
use crate::content::{Load, PATCHES_DIR};
use crate::manifest::PackId;
use crate::report::{KitPackError, KitPackErrorKind, Report};
use crate::source::{RelPath, read_json};
use kit_diag::SourceMap;

/// What a reload did.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum Reloaded {
    /// The document was recomposed.
    Recomposed(String),
    /// The document is lazy and not yet requested; it passed the checks
    /// mount makes, and its next request uses the new file.
    Pending(String),
    /// The file is not a document or patch (an asset, an extra file).
    NotADocument,
}

impl Content {
    /// Reloads `path` of pack `pack` after it changed on disk (or appeared,
    /// for a patch).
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
        let unknown_target = || {
            fail(
                KitPackErrorKind::UnknownPatchTarget {
                    path: target.clone(),
                }
                .into(),
            )
        };
        let Some(owner) = self.spec.owner(&target) else {
            if is_patch {
                return Err(unknown_target());
            }
            return Ok(Reloaded::NotADocument);
        };
        let (doc, member) = (owner.doc, owner.member);
        let previous = self.docs.get(&doc).cloned();
        let mut state = match &previous {
            Some(state) => state.clone(),
            None if is_patch && self.spec.is_open(owner.spec) => {
                DocState::new(owner.spec, self.spec.docs[owner.spec].load)
            }
            None if is_patch => return Err(unknown_target()),
            // A root file that appeared after mount: remount instead.
            None => return Err(fail(unknown_one(&doc))),
        };
        let patch_digest = if is_patch {
            let source = self.layers[layer].source.clone();
            let (file, node) = read_json(sources, source.as_ref(), path)
                .map_err(|e| fail(KitPackError::file(e)))?;
            let digest = sources.file(file).map(|f| sha256_bytes(f.text.as_bytes()));
            state.layer_mut(layer).files.insert(
                member,
                PatchFile {
                    file,
                    value: node.to_value(),
                },
            );
            state.classify(&self.reach);
            digest
        } else {
            let Some(base) = state.base.get_mut(&member) else {
                return Err(fail(unknown_one(&doc)));
            };
            base.data = BaseData::Unread;
            base.file = None;
            None
        };
        let was_composed = state.composed.clear();
        if !was_composed && state.load == Load::Lazy {
            let refused = self.precheck(&doc, &state, sources);
            if !refused.is_empty() {
                return Err(Report { errors: refused });
            }
            self.docs.insert(doc.clone(), state);
            if let Some(digest) = patch_digest {
                self.accepted_digests.insert((layer, path.clone()), digest);
            }
            if is_patch {
                self.list_patch(&doc, &target);
            }
            return Ok(Reloaded::Pending(doc));
        }
        let snapshot = (
            self.history.clone(),
            self.ledger.clone(),
            self.conflicts.clone(),
            self.accepted_digests.clone(),
        );
        let eager = self.spec.eager.docs.contains_key(&state.spec);
        self.docs.insert(doc.clone(), state);
        let mut result = self.compose_doc(&doc, sources);
        if result.is_ok() && eager {
            // An eager table changed: the post-merge pass and every
            // composed document referencing into it see it again.
            let mut errors = self.constraints(sources);
            errors.extend(self.composed_checks(sources));
            if !errors.is_empty() {
                result = Err(Report { errors });
            }
        }
        match result {
            Ok(()) => {
                if let Some(digest) = patch_digest {
                    self.accepted_digests.insert((layer, path.clone()), digest);
                }
                if is_patch {
                    self.list_patch(&doc, &target);
                }
                Ok(Reloaded::Recomposed(doc))
            }
            Err(report) => {
                match previous {
                    Some(previous) => self.docs.insert(doc, previous),
                    None => self.docs.remove(&doc),
                };
                (
                    self.history,
                    self.ledger,
                    self.conflicts,
                    self.accepted_digests,
                ) = snapshot;
                Err(report)
            }
        }
    }

    /// Lists `patches/<target>` of document `doc` in each supplying pack's
    /// files, in path order, with the role its layer now has (a new file
    /// in an earlier pack can turn a later pack's addition into a patch).
    fn list_patch(&mut self, doc: &str, target: &RelPath) {
        let Ok(path) = RelPath::parse(&format!("{PATCHES_DIR}/{target}")) else {
            return;
        };
        let member = self.spec.owner(target).map(|o| o.member);
        let Some((state, member)) = self.docs.get(doc).zip(member) else {
            return;
        };
        for patch in &state.patches {
            if !patch.files.contains_key(&member) {
                continue;
            }
            let role = state.role(patch.layer);
            let id = &self.layers[patch.layer].id;
            let Some(files) = self.packs.iter_mut().find(|p| &p.id == id) else {
                continue;
            };
            match files.files.iter_mut().find(|f| f.path == path) {
                Some(file) => file.role = role,
                None => {
                    let at = files.files.partition_point(|f| f.path < path);
                    files.files.insert(
                        at,
                        PackFile {
                            path: path.clone(),
                            target: target.clone(),
                            role,
                        },
                    );
                }
            }
        }
    }
}
