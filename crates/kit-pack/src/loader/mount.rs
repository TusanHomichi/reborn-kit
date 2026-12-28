//! Mounting: classify every pack file once, compose the eager documents
//! and shape-check the lazy ones' patches.

use super::doc::{BaseFile, DocState, PatchFile};
use super::fingerprint::sha256_bytes;
use super::{AssetSource, Content, FileRole, Layer, LoadOptions, PackFile, PackFiles};
use crate::apply::History;
use crate::compose::Provenance;
use crate::content::{ASSETS_DIR, ContentSpec, Load, PATCHES_DIR, Placement};
use crate::discovery::OpenPack;
use crate::manifest::{GameExt, MANIFEST_FILE, PackId};
use crate::provenance::Ledger;
use crate::report::{KitPackError, KitPackErrorKind};
use crate::source::{RelPath, read_json};
use kit_diag::{JsonPointer, Location, SourceMap, Span};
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
        ledger: (options.provenance == Provenance::On).then(|| Ledger::new(reach.clone())),
        conflicts: Vec::new(),
        asset_conflicts: Vec::new(),
        reach,
        accepted_digests: BTreeMap::new(),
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
        let manifest_sha256 = sources
            .file(pack.manifest_file)
            .map(|f| sha256_bytes(f.text.as_bytes()))
            .or_else(|| {
                RelPath::parse(MANIFEST_FILE)
                    .ok()
                    .and_then(|p| pack.source.read(&p).ok())
                    .map(|b| sha256_bytes(&b))
            })
            .unwrap_or([0u8; 32]);
        content.layers.push(Layer {
            id: id.clone(),
            version: pack.manifest.version.clone(),
            manifest_sha256,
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
    errors.extend(content.classify_assets());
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
    // Resolve the shared tables first. Family members can then check their
    // references and rules during composition, before dropping large trees.
    let mut names: Vec<_> = content.docs.keys().cloned().collect();
    names.sort_by_key(|name| {
        !content
            .spec
            .eager
            .docs
            .contains_key(&content.docs[name].spec)
    });
    for name in names {
        match content.docs[&name].load {
            Load::Eager => {
                if let Err(report) = content.compose_doc(&name, sources) {
                    errors.extend(report.errors);
                    failed.insert(name);
                }
            }
            Load::Lazy => {
                let refused = content.precheck(&name, &content.docs[&name], sources);
                if !refused.is_empty() {
                    errors.extend(refused);
                    failed.insert(name);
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
                Err(mut e) => {
                    // Classification can fail before reading this file. Keep
                    // the physical path (including assets/ or patches/), and
                    // preserve any more precise location from the reader.
                    e.at.get_or_insert_with(|| Location {
                        file: self
                            .sources
                            .register_path(pack.source.label(), path.as_str()),
                        span: Span::default(),
                        pointer: JsonPointer::root(),
                    });
                    self.errors.push(e.in_pack(id));
                }
            }
        }
        if kind.is_root() {
            self.required(id);
        }
        self.content.packs.push(PackFiles {
            id: id.clone(),
            kind,
            ext_affects_saves: pack.manifest.game.affects_saves(pack.manifest.kind),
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
            state
                .base
                .insert(owner.member, BaseFile::unread(path.clone()));
            return Ok(used(path.clone(), FileRole::Doc));
        }
        if let Some(target) = path.strip_dir(PATCHES_DIR) {
            let content = &mut *self.content;
            let owner = content
                .spec
                .owner(&target)
                .filter(|o| content.docs.contains_key(&o.doc) || content.spec.is_open(o.spec));
            let Some(owner) = owner else {
                return Err(KitPackErrorKind::UnknownPatchTarget { path: target }.into());
            };
            let (file, node) =
                read_json(self.sources, pack.source.as_ref(), path).map_err(KitPackError::file)?;
            if let Some(src) = self.sources.file(file) {
                content
                    .accepted_digests
                    .insert((layer, path.clone()), sha256_bytes(src.text.as_bytes()));
            }
            let load = content.spec.docs[owner.spec].load;
            let state = content
                .docs
                .entry(owner.doc)
                .or_insert_with(|| DocState::new(owner.spec, load));
            state.layer_mut(layer).files.insert(
                owner.member,
                PatchFile {
                    file,
                    value: node.to_value(),
                },
            );
            state.classify(&content.reach);
            let role = state.role(layer);
            return Ok(used(target, role));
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
