//! The one loader. Runtime mounting, the mod manager's pre-check and a CLI
//! validator all go through [`load`]; [`check`] is `load` followed by
//! composing every lazy document, collecting the same errors through the
//! same code.
//!
//! Each pack lists its files once and each file is parsed once per load.
//! The root (base, sandbox or total conversion) supplies documents at their
//! placements; overlays supply `patches/`, `assets/` and the game's extra
//! directories. Patches are parsed and shape-checked at mount; a lazy
//! document's base files are read only when [`Content::doc`] asks for it.
//! Errors are collected (never just the first) and located by file, token
//! span and JSON pointer.

mod doc;
mod locate;
mod reload;
mod shorthand;

pub use reload::Reloaded;

use crate::apply::History;
use crate::compose::{DocWire, Pack, Provenance, encode_doc};
use crate::constraints::{CheckCx, Violation, check as check_constraints};
use crate::content::{ASSETS_DIR, ContentSpec, Load, PATCHES_DIR, Placement};
use crate::discovery::OpenPack;
use crate::error::Seg;
use crate::key::Key;
use crate::manifest::{GameExt, MANIFEST_FILE, PackId, PackKind};
use crate::node::Node;
use crate::provenance::{Conflict, Ledger, Off, Policy, Severity};
use crate::report::{KitPackError, KitPackErrorKind, Report, locate, pointer_of};
use crate::source::{PackSource, RelPath, read_json};
use crate::ty::{Ty, named_tables};
use crate::wire::encode;
use doc::{BaseFile, ComposeCx, DocState, PatchFile};
use kit_diag::{Location, SourceMap};
use serde::de::DeserializeOwned;
use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

/// How a load treats capabilities, provenance and conflicts.
#[derive(Debug, Clone)]
pub struct LoadOptions {
    /// Capabilities the host provides (a pack needing another fails).
    pub host_caps: BTreeSet<String>,
    /// Whether to keep the write ledger (conflict classification).
    pub provenance: Provenance,
    /// Which conflict kinds refuse the mod set.
    pub policy: Policy,
}

impl Default for LoadOptions {
    fn default() -> Self {
        Self {
            host_caps: BTreeSet::new(),
            provenance: Provenance::On,
            policy: Policy::default(),
        }
    }
}

/// What a pack file was used for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FileRole {
    /// A document file in the root.
    Doc,
    /// A document patch (overlay `patches/`).
    Patch,
    /// An asset (root file outside documents, or overlay `assets/`).
    Asset,
    /// A file in one of the game's extra directories (overlay only).
    Extra,
}

/// One file a pack contributed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PackFile {
    /// Path inside the pack.
    pub path: RelPath,
    /// Pack path it applies to (below `patches/` or `assets/`, else `path`).
    pub target: RelPath,
    /// What it was used for.
    pub role: FileRole,
}

/// The files one active pack contributed, as the loader used them.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PackFiles {
    /// Pack id.
    pub id: PackId,
    /// Pack kind.
    pub kind: PackKind,
    /// Whether the pack's game extension changes what a save means.
    pub ext_affects_saves: bool,
    /// Files in pack order.
    pub files: Vec<PackFile>,
}

/// Which pack supplies an asset.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AssetSource {
    /// Load-order layer (0 is the root).
    pub layer: usize,
    /// Pack id.
    pub pack: PackId,
}

pub(crate) struct Layer {
    pub(crate) id: PackId,
    pub(crate) source: Arc<dyn PackSource>,
    pub(crate) caps: BTreeSet<String>,
}

/// Mounted content: composed eager documents, pending lazy ones, assets and
/// the provenance of every write.
pub struct Content {
    pub(crate) spec: ContentSpec,
    pub(crate) options: LoadOptions,
    pub(crate) layers: Vec<Layer>,
    pub(crate) docs: BTreeMap<String, DocState>,
    /// Every asset and the pack that supplies it (latest layer wins).
    pub assets: BTreeMap<RelPath, AssetSource>,
    pub(crate) asset_layers: BTreeMap<RelPath, Vec<usize>>,
    /// Files each active pack contributed, in load order.
    pub packs: Vec<PackFiles>,
    pub(crate) history: History,
    pub(crate) ledger: Option<Ledger>,
    pub(crate) conflicts: Vec<Conflict>,
}

impl std::fmt::Debug for Content {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Content")
            .field("docs", &self.docs.keys().collect::<Vec<_>>())
            .field("packs", &self.packs)
            .finish_non_exhaustive()
    }
}

impl Content {
    /// A composed document (eager, or lazy and already requested).
    #[must_use]
    pub fn get(&self, doc: &str) -> Option<&Node> {
        self.docs.get(doc)?.composed.as_ref()
    }

    /// A document, composing a lazy one on its first request.
    ///
    /// # Errors
    ///
    /// The document is unknown, or reading, decoding or patching it failed.
    pub fn doc(&mut self, doc: &str, sources: &mut SourceMap) -> Result<&Node, Report> {
        if self.get(doc).is_none() {
            self.compose_lazy(doc, sources)?;
        }
        self.get(doc).ok_or_else(|| unknown(doc))
    }

    /// Document instance names, with whether each is composed yet.
    pub fn doc_names(&self) -> impl Iterator<Item = (&str, bool)> {
        self.docs
            .iter()
            .map(|(n, d)| (n.as_str(), d.composed.is_some()))
    }

    /// The wire form of a composed document.
    #[must_use]
    pub fn value(&self, doc: &str) -> Option<DocWire> {
        let state = self.docs.get(doc)?;
        let spec = self.spec.pack.docs.get(&state.spec)?;
        state.composed.as_ref().map(|n| encode_doc(spec, n))
    }

    /// Every row of a named table in an eager document, decoded as `T`
    /// (the row's wire form without its key fields).
    ///
    /// # Errors
    ///
    /// The table is unknown, or a row does not decode as `T`.
    pub fn rows<T: DeserializeOwned>(&self, table: &str) -> Result<Vec<(Key, T)>, KitPackError> {
        let named = named_tables(&self.spec.pack);
        let loc = named.get(table).ok_or_else(|| unknown_one(table))?;
        let mut node = self.get(loc.doc).ok_or_else(|| unknown_one(table))?;
        for f in &loc.fields {
            node = match node {
                Node::Struct(m) => m.get(*f).ok_or_else(|| unknown_one(table))?,
                _ => return Err(unknown_one(table)),
            };
        }
        let Node::Table(t) = node else {
            return Err(unknown_one(table));
        };
        t.order()
            .map(|key| {
                let row_ty = loc.ty.row_ty(key).unwrap_or(&Ty::Any);
                let value = encode(row_ty, &t.rows[key]);
                serde_json::from_value(value)
                    .map(|v| (key.clone(), v))
                    .map_err(|e| {
                        KitPackErrorKind::Decode(kit_diag::DecodeErrorKind::Custom(e.to_string()))
                            .into()
                    })
            })
            .collect()
    }

    /// Every classified conflict so far, sorted.
    #[must_use]
    pub fn conflicts(&self) -> &[Conflict] {
        &self.conflicts
    }

    /// The write ledger, when provenance is on.
    #[must_use]
    pub fn ledger(&self) -> Option<&Ledger> {
        self.ledger.as_ref()
    }

    /// The semantic history (deletes and additions by writer).
    #[must_use]
    pub fn history(&self) -> &History {
        &self.history
    }

    /// The pack behind a ledger or conflict writer position.
    #[must_use]
    pub fn writer(&self, position: u32) -> Option<&PackId> {
        self.layers.get(position as usize + 1).map(|l| &l.id)
    }

    /// Composes every pending lazy document, collecting every error.
    ///
    /// # Errors
    ///
    /// Every document that failed.
    pub fn compose_all(&mut self, sources: &mut SourceMap) -> Result<(), Report> {
        let pending: Vec<String> = self
            .docs
            .iter()
            .filter(|(_, d)| d.composed.is_none())
            .map(|(n, _)| n.clone())
            .collect();
        let mut errors = Vec::new();
        for name in pending {
            if let Err(report) = self.compose_lazy(&name, sources) {
                errors.extend(report.errors);
            }
        }
        if errors.is_empty() {
            Ok(())
        } else {
            Err(Report { errors })
        }
    }

    fn assets_at(&self, layer: usize) -> BTreeMap<RelPath, usize> {
        self.asset_layers
            .iter()
            .filter_map(|(p, ls)| {
                ls.iter()
                    .rev()
                    .find(|l| **l <= layer)
                    .map(|l| (p.clone(), *l))
            })
            .collect()
    }

    /// Reads (if needed) and composes one document, recording its writes.
    /// On failure nothing changes.
    pub(crate) fn compose_doc(
        &mut self,
        name: &str,
        sources: &mut SourceMap,
    ) -> Result<(), Report> {
        let Some(state) = self.docs.get(name) else {
            return Err(unknown(name));
        };
        let mut state = state.clone();
        let mut errors = Vec::new();
        let layer0 = &self.layers[0];
        for base in state.base.values_mut().filter(|b| b.value.is_none()) {
            match read_json(sources, layer0.source.as_ref(), &base.path) {
                Ok((file, node)) => {
                    base.file = Some(file);
                    base.value = Some(node.to_value());
                }
                Err(e) => errors.push(KitPackError::file(e).in_pack(&layer0.id)),
            }
        }
        if !errors.is_empty() {
            return Err(Report { errors });
        }
        let spec = &self.spec.pack.docs[&state.spec];
        let bindings: Vec<_> = self.spec.bindings(&state.spec).collect();
        let caps: Vec<BTreeSet<String>> = self.layers.iter().map(|l| l.caps.clone()).collect();
        let assets = |layer: usize| self.assets_at(layer);
        let cx = ComposeCx {
            name,
            spec,
            bindings,
            caps: &caps,
            assets: &assets,
            sources,
        };
        let mut history = History::default();
        let mut ledger = self.ledger.as_ref().map(Ledger::branch);
        let mut conflicts = Vec::new();
        let composed = match &mut ledger {
            Some(ledger) => doc::compose(&cx, &state, &mut history, ledger, &mut conflicts),
            None => doc::compose(&cx, &state, &mut history, &mut Off, &mut conflicts),
        };
        let node = composed.map_err(|f| Report {
            errors: vec![f.error.in_pack(&self.layers[f.layer].id)],
        })?;
        if let Some(ledger) = &mut ledger {
            conflicts.append(&mut ledger.conflicts);
        }
        let refused = self.refused(&state, &conflicts, sources);
        if !refused.is_empty() {
            return Err(Report { errors: refused });
        }
        state.composed = Some(node);
        self.docs.insert(name.to_owned(), state);
        self.history.forget_doc(name);
        self.history.absorb(history);
        if let (Some(global), Some(branch)) = (&mut self.ledger, ledger) {
            global.forget_doc(name);
            global.absorb(branch);
        }
        let in_doc = |c: &Conflict| matches!(c.path.first(), Some(Seg::Doc(d)) if d == name);
        self.conflicts.retain(|c| !in_doc(c));
        self.conflicts.extend(conflicts);
        self.conflicts.sort();
        self.conflicts.dedup();
        Ok(())
    }

    fn compose_lazy(&mut self, name: &str, sources: &mut SourceMap) -> Result<(), Report> {
        match self.docs.get(name) {
            None => Err(unknown(name)),
            Some(d) if d.composed.is_some() => Ok(()),
            Some(_) => self.compose_doc(name, sources),
        }
    }

    /// Conflicts the policy refuses, located in the later pack's patch.
    fn refused(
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
        let mut layers: Vec<&doc::LayerPatch> = state.patches.iter().rev().collect();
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
            .find_map(|(file, value)| locate::spell(root, path, value).map(|p| (file, p)))?;
        Some(locate(sources, file, pointer))
    }

    /// Whether every eager document composed: post-merge constraints read
    /// the whole merged state, and a missing document would make every
    /// reference into it dangle.
    fn merged(&self) -> bool {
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

fn unknown_one(doc: &str) -> KitPackError {
    KitPackErrorKind::UnknownDoc {
        doc: doc.to_owned(),
    }
    .into()
}

fn unknown(doc: &str) -> Report {
    Report {
        errors: vec![unknown_one(doc)],
    }
}

/// Loads `packs` (root first, then overlays in load order).
///
/// # Errors
///
/// Every error found: layout, manifests and capabilities, file syntax,
/// patch shape and application, refused conflicts, and post-merge
/// constraints of the eager documents (checked once every eager document
/// composed, so one failure does not cascade into false references).
pub fn load<Ext: GameExt>(
    spec: &ContentSpec,
    packs: &[&OpenPack<Ext>],
    options: &LoadOptions,
    sources: &mut SourceMap,
) -> Result<Content, Report> {
    let Some(Mounted {
        mut content,
        mut errors,
        ..
    }) = mount(spec, packs, options, sources)
    else {
        return Err(no_root());
    };
    if content.merged() {
        errors.extend(content.constraints(sources));
    }
    if errors.is_empty() {
        Ok(content)
    } else {
        Err(Report { errors })
    }
}

/// Validates `packs` exactly as [`load`] would and composes every lazy
/// document too, returning every error: a failing eager document does not
/// hide the lazy documents' errors, and a document is reported once.
pub fn check<Ext: GameExt>(
    spec: &ContentSpec,
    packs: &[&OpenPack<Ext>],
    options: &LoadOptions,
    sources: &mut SourceMap,
) -> Report {
    let Some(Mounted {
        mut content,
        mut errors,
        failed,
    }) = mount(spec, packs, options, sources)
    else {
        return no_root();
    };
    if content.merged() {
        errors.extend(content.constraints(sources));
    }
    let pending: Vec<String> = content
        .docs
        .iter()
        .filter(|(name, d)| d.composed.is_none() && !failed.contains(*name))
        .map(|(name, _)| name.clone())
        .collect();
    for name in pending {
        if let Err(report) = content.compose_lazy(&name, sources) {
            errors.extend(report.errors);
        }
    }
    Report { errors }
}

fn no_root() -> Report {
    Report {
        errors: vec![KitPackError::from(KitPackErrorKind::BadLoadOrder {
            index: 0,
            kind: PackKind::Overlay,
        })],
    }
}

/// Mounted packs before post-merge constraints.
struct Mounted {
    content: Content,
    errors: Vec<KitPackError>,
    /// Documents that already reported an error.
    failed: BTreeSet<String>,
}

/// Classifies every pack file, composes the eager documents and
/// shape-checks the lazy ones' patches; `None` without any pack.
fn mount<Ext: GameExt>(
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
