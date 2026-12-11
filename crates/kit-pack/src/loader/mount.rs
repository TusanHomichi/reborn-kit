//! Mounting: classify every pack file once, compose the eager documents
//! and shape-check the lazy ones' patches.

use super::doc::{self, BaseFile, DocState, PatchFile};
use super::{AssetSource, Content, FileRole, Layer, LoadOptions, PackFile, PackFiles, unknown_one};
use crate::apply::History;
use crate::compose::Provenance;
use crate::content::{ASSETS_DIR, ContentSpec, Load, PATCHES_DIR, Placement};
use crate::discovery::OpenPack;
use crate::manifest::{GameExt, MANIFEST_FILE, PackId};
use crate::provenance::Ledger;
use crate::report::{KitPackError, KitPackErrorKind};
use crate::source::{RelPath, read_json};
use kit_diag::SourceMap;
use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

/// Mounted packs before post-merge constraints.
pub(super) struct Mounted {
    pub(super) content: Content,
    pub(super) errors: Vec<KitPackError>,
    /// Documents that already reported an error.
    pub(super) failed: BTreeSet<String>,
}

/// Classifies every pack file, composes the eager documents and
/// shape-checks the lazy ones' patches; `None` without any pack.
pub(super) fn mount<Ext: GameExt>(
    spec: &ContentSpec,
    packs: &[&OpenPack<Ext>],
    options: &LoadOptions,
    sources: &mut SourceMap,
) -> Option<Mounted> {
    let mut errors = Vec::new();
    if packs.is_empty() {
        return None;
    }
    let reach = reach(&packs[1..]);
    let mut content = Content {
        spec: spec.clone(),
        options: options.clone(),
        layers: Vec::new(),
        docs: BTreeMap::new(),
        assets: BTreeMap::new(),
        asset_layers: BTreeMap::new(),
        packs: Vec::new(),
        history: History::default(),
        ledger: (options.provenance == Provenance::On).then(|| Ledger::new(reach)),
        conflicts: Vec::new(),
    };
    for (layer, pack) in packs.iter().enumerate() {
        let id = &pack.manifest.id;
        let kind = pack.manifest.kind;
        if (layer == 0) != kind.is_root() {
            errors.push(
                KitPackError::from(KitPackErrorKind::BadLoadOrder { index: layer, kind })
                    .in_pack(id),
            );
        }
        for capability in &pack.manifest.capabilities {
            if !options.host_caps.contains(capability) {
                let kind = KitPackErrorKind::MissingHostCapability {
                    capability: capability.clone(),
                };
                errors.push(KitPackError::from(kind).in_pack(id));
            }
        }
        content.layers.push(Layer {
            id: id.clone(),
            source: Arc::clone(&pack.source),
            caps: pack.manifest.capabilities.clone(),
        });
        let mut mount = Mount {
            content: &mut content,
            sources,
            errors: &mut errors,
        };
        mount.pack(layer, pack);
    }
    let failed = mount_docs(&mut content, sources, &mut errors);
    Some(Mounted {
        content,
        errors,
        failed,
    })
}

/// Composes the eager documents and shape-checks the lazy ones' patches.
fn mount_docs(
    content: &mut Content,
    sources: &mut SourceMap,
    errors: &mut Vec<KitPackError>,
) -> BTreeSet<String> {
    let mut failed = BTreeSet::new();
    let names: Vec<(String, Load)> = content
        .docs
        .iter()
        .map(|(n, d)| (n.clone(), d.load))
        .collect();
    for (name, load) in names {
        match load {
            Load::Eager => {
                if let Err(report) = content.compose_doc(&name, sources) {
                    errors.extend(report.errors);
                    failed.insert(name);
                }
            }
            Load::Lazy => {
                let state = &content.docs[&name];
                let spec = &content.spec.pack.docs[&state.spec];
                let bindings: Vec<_> = content.spec.bindings(&state.spec).collect();
                for layer in &state.patches {
                    let caps = &content.layers[layer.layer].caps;
                    if let Err(e) = doc::shape_check(spec, &bindings, layer, caps, sources) {
                        errors.push(e.in_pack(&content.layers[layer.layer].id));
                        failed.insert(name.clone());
                    }
                }
            }
        }
    }
    failed
}

/// `reach[later][earlier]` over overlay positions: the later pack requires
/// or loads after the earlier one, or the earlier one loads before it,
/// directly or transitively.
fn reach<Ext>(overlays: &[&OpenPack<Ext>]) -> Vec<Vec<bool>> {
    let n = overlays.len();
    let mut reach = vec![vec![false; n]; n];
    for (later, l) in overlays.iter().enumerate() {
        for (earlier, e) in overlays[..later].iter().enumerate() {
            let r = &l.manifest.relations;
            reach[later][earlier] = r.requires.contains_key(&e.manifest.id)
                || r.load_after.contains(&e.manifest.id)
                || e.manifest.relations.load_before.contains(&l.manifest.id);
        }
    }
    for mid in 0..n {
        for later in 0..n {
            if reach[later][mid] {
                for earlier in 0..n {
                    if reach[mid][earlier] {
                        reach[later][earlier] = true;
                    }
                }
            }
        }
    }
    reach
}

/// Lists and classifies one pack's files.
struct Mount<'a> {
    content: &'a mut Content,
    sources: &'a mut SourceMap,
    errors: &'a mut Vec<KitPackError>,
}

impl Mount<'_> {
    fn pack<Ext: GameExt>(&mut self, layer: usize, pack: &OpenPack<Ext>) {
        let id = &pack.manifest.id;
        let kind = pack.manifest.kind;
        let files = match pack.source.list() {
            Ok(files) => files,
            Err(e) => {
                self.errors
                    .push(KitPackError::from(KitPackErrorKind::Source(e)).in_pack(id));
                return;
            }
        };
        let mut used = Vec::new();
        for path in files {
            if path.as_str() == MANIFEST_FILE {
                continue;
            }
            match self.file(layer, kind.is_root(), &path, pack) {
                Ok(file) => used.push(file),
                Err(e) => self.errors.push(e.in_pack(id)),
            }
        }
        if kind.is_root() {
            self.required(id);
        }
        self.content.packs.push(PackFiles {
            id: id.clone(),
            kind,
            ext_affects_saves: pack.manifest.game.affects_saves(),
            files: used,
        });
    }

    fn required(&mut self, id: &PackId) {
        for (name, entry) in &self.content.spec.docs {
            let present = match entry.placement {
                Placement::EachFile { .. } => true,
                _ => self.content.docs.contains_key(name),
            };
            if entry.required && !present {
                let kind = KitPackErrorKind::MissingRequiredDoc { doc: name.clone() };
                self.errors.push(KitPackError::from(kind).in_pack(id));
            }
        }
    }

    fn file<Ext>(
        &mut self,
        layer: usize,
        root: bool,
        path: &RelPath,
        pack: &OpenPack<Ext>,
    ) -> Result<PackFile, KitPackError> {
        let used = |target: RelPath, role| PackFile {
            path: path.clone(),
            target,
            role,
        };
        if root {
            let Some(owner) = self.content.spec.owner(path) else {
                self.asset(layer, path, &pack.manifest.id);
                return Ok(used(path.clone(), FileRole::Asset));
            };
            let load = self.content.spec.docs[owner.spec].load;
            let state = self
                .content
                .docs
                .entry(owner.doc)
                .or_insert_with(|| DocState::new(owner.spec, load));
            state.base.insert(
                owner.member,
                BaseFile {
                    path: path.clone(),
                    file: None,
                    value: None,
                },
            );
            return Ok(used(path.clone(), FileRole::Doc));
        }
        if let Some(target) = path.strip_dir(PATCHES_DIR) {
            let owner = self.content.spec.owner(&target);
            let Some(owner) = owner.filter(|o| self.content.docs.contains_key(&o.doc)) else {
                return Err(KitPackErrorKind::UnknownPatchTarget { path: target }.into());
            };
            let (file, node) =
                read_json(self.sources, pack.source.as_ref(), path).map_err(KitPackError::file)?;
            let state = self
                .content
                .docs
                .get_mut(&owner.doc)
                .ok_or_else(|| unknown_one(&owner.doc))?;
            state.layer_mut(layer).files.insert(
                owner.member,
                PatchFile {
                    file,
                    value: node.to_value(),
                },
            );
            return Ok(used(target, FileRole::Patch));
        }
        if let Some(target) = path.strip_dir(ASSETS_DIR) {
            if let Some(owner) = self.content.spec.owner(&target) {
                let kind = KitPackErrorKind::DocumentAsAsset {
                    path: target,
                    doc: owner.doc,
                };
                return Err(kind.into());
            }
            self.asset(layer, &target, &pack.manifest.id);
            return Ok(used(target, FileRole::Asset));
        }
        if self
            .content
            .spec
            .extra_dirs
            .iter()
            .any(|d| path.strip_dir(d.as_str()).is_some())
        {
            return Ok(used(path.clone(), FileRole::Extra));
        }
        Err(KitPackErrorKind::UnexpectedFile {
            path: path.clone(),
            kind: pack.manifest.kind,
        }
        .into())
    }

    fn asset(&mut self, layer: usize, target: &RelPath, pack: &PackId) {
        self.content.assets.insert(
            target.clone(),
            AssetSource {
                layer,
                pack: pack.clone(),
            },
        );
        self.content
            .asset_layers
            .entry(target.clone())
            .or_default()
            .push(layer);
    }
}
