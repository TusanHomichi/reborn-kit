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

mod assets;
mod budget;
mod checks;
pub(crate) mod doc;
mod fingerprint;
pub(crate) mod locate;
mod mount;
mod precheck;
mod reload;
mod rules;
mod semantic;
pub(crate) mod shorthand;

pub use assets::{AssetConflict, AssetFile};
pub use fingerprint::{PackFingerprint, StackFingerprint};
pub use reload::Reloaded;
pub use rules::{Finding, Rule, RuleCx};
pub use semantic::{
    SemanticClaim, SemanticConflict, SemanticDuplicate, SemanticResolution, SemanticWinner,
};

use crate::apply::History;
use crate::compose::{DocWire, Provenance};
use crate::content::ContentSpec;
use crate::discovery::OpenPack;
use crate::error::Seg;
use crate::key::Key;
use crate::manifest::{GameExt, PackId, PackKind};
use crate::node::Node;
use crate::provenance::{Conflict, Ledger, Off, Policy};
use crate::report::{KitPackError, KitPackErrorKind, Report};
use crate::source::{PackSource, RelPath, read_json};
use crate::ty::{Ty, named_tables};
use crate::wire::encode;
use doc::{BaseData, ComposeCx, DocComposed, DocState};
use kit_diag::{FileId, SourceMap};
use mount::{Mounted, mount};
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
    /// The game's own checks over composed documents.
    pub rules: Vec<Arc<dyn Rule>>,
}

impl Default for LoadOptions {
    fn default() -> Self {
        Self {
            host_caps: BTreeSet::new(),
            provenance: Provenance::On,
            policy: Policy::default(),
            rules: Vec::new(),
        }
    }
}

// Rules are shared across threads with the options that hold them.
const _: fn() = || {
    fn send_sync<T: Send + Sync>() {}
    send_sync::<LoadOptions>();
    send_sync::<Content>();
};

/// What a pack file was used for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum FileRole {
    /// A document file in the root.
    Doc,
    /// A document patch (overlay `patches/`).
    Patch,
    /// A whole new member of an open family (overlay `patches/`, where the
    /// root has no file of that name and no earlier pack this one orders
    /// itself after supplied one).
    Added,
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
    pub(crate) version: semver::Version,
    pub(crate) manifest_sha256: [u8; 32],
    pub(crate) source: Arc<dyn PackSource>,
    pub(crate) caps: BTreeSet<String>,
}

/// Validate a lazy document without publishing its writes or holding its tree.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Composition {
    ValidateLazy,
    Publish,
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
    pub(crate) asset_conflicts: Vec<AssetConflict>,
    /// `reach[later][earlier]` over overlay positions (see the ledger).
    pub(crate) reach: Vec<Vec<bool>>,
    /// Retained SHA-256 digests for accepted mounted/reloaded file contents.
    pub(crate) accepted_digests: BTreeMap<(usize, RelPath), [u8; 32]>,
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
    /// Number of mounted pack layers (`0` is the root; overlays follow).
    #[must_use]
    pub fn layer_count(&self) -> usize {
        self.layers.len()
    }

    /// Pack identifier at load-order `layer`, or `None` if out of range.
    #[must_use]
    pub fn layer_id(&self, layer: usize) -> Option<&PackId> {
        self.layers.get(layer).map(|l| &l.id)
    }

    /// Pack version at load-order `layer`, or `None` if out of range.
    #[must_use]
    pub fn layer_version(&self, layer: usize) -> Option<&semver::Version> {
        self.layers.get(layer).map(|l| &l.version)
    }

    /// Whether `later_layer` is ordered after `earlier_layer` (directly or
    /// transitively via `requires`, `load_after`, or `load_before`, or because
    /// `earlier_layer` is the root at layer `0`).
    #[must_use]
    pub fn is_ordered_after(&self, later_layer: usize, earlier_layer: usize) -> bool {
        if later_layer >= self.layers.len()
            || earlier_layer >= self.layers.len()
            || later_layer <= earlier_layer
        {
            return false;
        }
        earlier_layer == 0 || self.reach[later_layer - 1][earlier_layer - 1]
    }

    /// Parsed inputs to a document, in load order and then member order.
    /// The IDs refer to the [`SourceMap`] supplied to the loader. This
    /// skips unread lazy files and never reads a source or materializes a
    /// compact tree. A missing document has no inputs.
    pub fn document_sources<'a>(
        &'a self,
        doc: &str,
    ) -> impl DoubleEndedIterator<Item = FileId> + use<'a> {
        self.docs.get(doc).into_iter().flat_map(|state| {
            let base = state.base.values().filter_map(|input| input.file);
            let patches = state
                .patches
                .iter()
                .flat_map(|layer| layer.files.values().map(|patch| patch.file));
            base.chain(patches)
        })
    }

    /// A composed document (eager, or lazy and already requested).
    #[must_use]
    pub fn get(&self, doc: &str) -> Option<&Node> {
        let state = self.docs.get(doc)?;
        let spec = self.spec.pack.docs.get(&state.spec)?;
        state.composed_node(spec)
    }

    /// A document, composing a lazy one on its first request.
    ///
    /// # Errors
    ///
    /// The document is unknown, or reading, decoding or patching it failed.
    pub fn doc(&mut self, doc: &str, sources: &mut SourceMap) -> Result<&Node, Report> {
        if !self.docs.get(doc).is_some_and(DocState::is_composed) {
            self.compose_lazy(doc, sources)?;
        }
        self.get(doc).ok_or_else(|| unknown(doc))
    }

    /// Document instance names, with whether each is composed yet.
    pub fn doc_names(&self) -> impl Iterator<Item = (&str, bool)> {
        self.docs.iter().map(|(n, d)| (n.as_str(), d.is_composed()))
    }

    /// The wire form of a composed document. For a compact family this
    /// decodes one member without retaining a new tree. Use [`Self::decode_as`]
    /// to deserialize a single-file document directly into a typed Rust struct,
    /// or [`Self::get`] for repeated access to the same member's [`Node`].
    #[must_use]
    pub fn value(&self, doc: &str) -> Option<DocWire> {
        let state = self.docs.get(doc)?;
        let spec = self.spec.pack.docs.get(&state.spec)?;
        state.wire_value(spec)
    }

    /// Decode one composed file as `T`. Compact members stream from the
    /// validated snapshot where that preserves numeric precision and depth.
    /// Other documents use the same conversion as [`Self::value`].
    ///
    /// # Errors
    ///
    /// The document is unknown, still pending, a merged directory, or does
    /// not decode as `T`. Call [`Self::doc`] to compose a lazy file first.
    pub fn decode_as<T: DeserializeOwned>(&self, doc: &str) -> Result<T, KitPackError> {
        let state = self.docs.get(doc).ok_or_else(|| unknown_one(doc))?;
        let spec = self
            .spec
            .pack
            .docs
            .get(&state.spec)
            .ok_or_else(|| unknown_one(doc))?;
        state.decode_as(doc, spec)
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
                serde_json::from_value(encode(row_ty, &t.rows[key]))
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
            .filter(|(_, d)| !d.is_composed())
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
        self.compose_for(name, sources, Composition::Publish)
    }

    fn compose_for(
        &mut self,
        name: &str,
        sources: &mut SourceMap,
        purpose: Composition,
    ) -> Result<(), Report> {
        let Some(state) = self.docs.get(name) else {
            return Err(unknown(name));
        };
        let mut state = state.clone();
        let mut errors = Vec::new();
        let layer0 = &self.layers[0];
        for base in state.base.values_mut().filter(|b| b.is_unread()) {
            match read_json(sources, layer0.source.as_ref(), &base.path) {
                Ok((file, node)) => {
                    base.file = Some(file);
                    base.data = BaseData::Value(node.to_value());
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
        let ids: Vec<PackId> = self.layers.iter().map(|l| l.id.clone()).collect();
        let assets = |layer: usize| self.assets_at(layer);
        let cx = ComposeCx {
            name,
            spec,
            bindings,
            caps: &caps,
            ids: &ids,
            assets: &assets,
            sources,
        };
        let mut history = History::default();
        let mut ledger = self.ledger.as_ref().map(Ledger::branch);
        let mut conflicts = Vec::new();
        let mut changes = Vec::new();
        let observer = budget::observe(
            &self.spec.eager,
            name,
            ledger.is_some() && !state.patches.is_empty(),
            &mut changes,
        );
        let composed = match &mut ledger {
            Some(ledger) => {
                doc::compose(&cx, &state, &mut history, ledger, &mut conflicts, observer)
            }
            None => doc::compose(
                &cx,
                &state,
                &mut history,
                &mut Off,
                &mut conflicts,
                observer,
            ),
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
        let mut errors = self.row_count_errors(name, &state, &node, ledger.as_ref(), sources);
        errors.extend(self.outgoing_checks(name, &state, &node, ledger.as_ref(), sources));
        if !errors.is_empty() {
            return Err(Report { errors });
        }
        if purpose == Composition::ValidateLazy {
            // Only keep the verified input. doc() will publish the tree,
            // provenance and conflicts together on first access, and a
            // reload before that point must still report Pending.
            for base in state.base.values_mut() {
                if let Some(file_id) = base.file
                    && let Some(src) = sources.file(file_id)
                {
                    self.accepted_digests.insert(
                        (0, base.path.clone()),
                        fingerprint::sha256_bytes(src.text.as_bytes()),
                    );
                }
                base.compact();
            }
            self.docs.insert(name.to_owned(), state);
            return Ok(());
        }
        for base in state.base.values() {
            if let Some(file_id) = base.file
                && let Some(src) = sources.file(file_id)
            {
                self.accepted_digests.insert(
                    (0, base.path.clone()),
                    fingerprint::sha256_bytes(src.text.as_bytes()),
                );
            }
        }
        let compact = self.spec.is_compact(&state.spec);
        state.budget_changes = changes;
        state.composed = if compact {
            state.compact(spec, node)
        } else {
            DocComposed::Node(node)
        };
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
            Some(d) if d.is_composed() => Ok(()),
            Some(_) => self.compose_doc(name, sources),
        }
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

fn mount_and_check<Ext: GameExt>(
    spec: &ContentSpec,
    packs: &[&OpenPack<Ext>],
    options: &LoadOptions,
    sources: &mut SourceMap,
) -> Result<(Content, Vec<KitPackError>, BTreeSet<String>), Report> {
    let Some(Mounted {
        mut content,
        mut errors,
        failed,
    }) = mount(spec, packs, options, sources)
    else {
        return Err(no_root());
    };
    if content.merged() {
        errors.extend(content.constraints(sources));
    }
    Ok((content, errors, failed))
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
    let (content, errors, _) = mount_and_check(spec, packs, options, sources)?;
    if errors.is_empty() {
        Ok(content)
    } else {
        Err(Report { errors })
    }
}

/// Validates `packs` exactly as [`check`] does (eager documents, post-merge
/// constraints and every lazy document) and returns the mounted [`Content`]
/// on success, avoiding a second load when the caller needs both full
/// validation and the mounted content. Lazy documents keep their checked
/// input snapshot and remain pending until first access or `Content::compose_all`.
///
/// # Errors
///
/// Every error [`check`] would report.
pub fn load_checked<Ext: GameExt>(
    spec: &ContentSpec,
    packs: &[&OpenPack<Ext>],
    options: &LoadOptions,
    sources: &mut SourceMap,
) -> Result<Content, Report> {
    let (mut content, mut errors, failed) = mount_and_check(spec, packs, options, sources)?;
    let pending: Vec<String> = content
        .docs
        .iter()
        .filter(|(name, d)| !d.is_composed() && !failed.contains(*name))
        .map(|(name, _)| name.clone())
        .collect();
    for name in pending {
        if let Err(report) = content.compose_for(&name, sources, Composition::ValidateLazy) {
            errors.extend(report.errors);
        }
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
    match load_checked(spec, packs, options, sources) {
        Ok(_) => Report::default(),
        Err(report) => report,
    }
}

fn no_root() -> Report {
    Report {
        errors: vec![KitPackError::from(KitPackErrorKind::BadLoadOrder {
            index: 0,
            kind: PackKind::Overlay,
        })],
    }
}
