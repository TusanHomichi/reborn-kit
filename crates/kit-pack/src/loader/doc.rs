//! One document's files across the load order, and its composition: decode
//! the root's base files, then apply each overlay layer's patch in order.
//! Mount, lazy requests and hot reload all compose through [`compose`].

use super::locate::patch_error;
use super::shorthand::{self, LayerCx};
use crate::apply::{ApplyCx, History};
use crate::compose::{DocPatch, DocWire, apply_doc, decode_added, decode_doc, parse_doc_patch};
use crate::content::{Binding, Load};
use crate::error::{PatchError, PatchErrorKind, SegRef};
use crate::manifest::PackId;
use crate::node::Node;
use crate::provenance::{Conflict, Op, Recorder};
use crate::report::{KitPackError, KitPackErrorKind, locate};
use crate::source::RelPath;
use crate::ty::{DocSpec, Layout, Ty};
use kit_diag::{FileId, JsonPointer, SourceMap};
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};

/// One parsed patch file.
#[derive(Debug, Clone)]
pub(crate) struct PatchFile {
    pub(crate) file: FileId,
    pub(crate) value: Value,
}

/// One overlay's patch files for a document, by merged-directory member
/// (`""` for a one-file document).
#[derive(Debug, Clone)]
pub(crate) struct LayerPatch {
    pub(crate) layer: usize,
    pub(crate) files: BTreeMap<String, PatchFile>,
    /// Whether the file is a whole new document rather than a patch: a
    /// member of an open family the root does not have, from a pack that
    /// orders itself after no earlier pack supplying it ([`DocState::classify`]).
    pub(crate) adds: bool,
}

/// One base file of the root.
#[derive(Debug, Clone)]
pub(crate) struct BaseFile {
    pub(crate) path: RelPath,
    pub(crate) file: Option<FileId>,
    pub(crate) value: Option<Value>,
}

/// Everything known about one document instance.
#[derive(Debug, Clone)]
pub(crate) struct DocState {
    /// Spec document name (the family name for a family member).
    pub(crate) spec: String,
    pub(crate) load: Load,
    /// Root files by merged-directory member.
    pub(crate) base: BTreeMap<String, BaseFile>,
    /// Overlay patches in load order.
    pub(crate) patches: Vec<LayerPatch>,
    /// The composed document, once composed.
    pub(crate) composed: Option<Node>,
}

impl DocState {
    pub(crate) fn new(spec: &str, load: Load) -> Self {
        Self {
            spec: spec.to_owned(),
            load,
            base: BTreeMap::new(),
            patches: Vec::new(),
            composed: None,
        }
    }

    /// The patch of overlay `layer`, inserted in layer order if new.
    pub(crate) fn layer_mut(&mut self, layer: usize) -> &mut LayerPatch {
        let at = self.patches.partition_point(|p| p.layer < layer);
        if self.patches.get(at).is_none_or(|p| p.layer != layer) {
            self.patches.insert(
                at,
                LayerPatch {
                    layer,
                    files: BTreeMap::new(),
                    adds: false,
                },
            );
        }
        &mut self.patches[at]
    }

    /// Decides which layers add the document: none when the root has it;
    /// otherwise the first layer, and every later one that orders itself
    /// after no earlier supplier (`reach[later][earlier]` over overlay
    /// positions), since it was written without knowing of the others. A
    /// layer that does order itself after one patches what it added.
    pub(crate) fn classify(&mut self, reach: &[Vec<bool>]) {
        let rooted = !self.base.is_empty();
        let layers: Vec<usize> = self.patches.iter().map(|p| p.layer).collect();
        for (i, patch) in self.patches.iter_mut().enumerate() {
            let depends = |earlier: &usize| {
                reach
                    .get(patch.layer - 1)
                    .and_then(|r| r.get(earlier - 1))
                    .copied()
                    .unwrap_or(false)
            };
            patch.adds = !rooted && !layers[..i].iter().any(depends);
        }
    }

    /// The layer that first added this document, when overlay `layer` adds
    /// it too without ordering itself after that one: the root has no such
    /// file, so `layer`'s file is read as a whole new document, and a
    /// patch there is most likely missing its load order.
    pub(crate) fn unordered_adder(&self, layer: usize) -> Option<usize> {
        let first = self.patches.first()?;
        let adds = self.patches.iter().any(|p| p.layer == layer && p.adds);
        (self.base.is_empty() && adds && first.layer != layer).then_some(first.layer)
    }

    /// What overlay `layer`'s files are to this document.
    pub(crate) fn role(&self, layer: usize) -> super::FileRole {
        let adds = self.patches.iter().any(|p| p.layer == layer && p.adds);
        if adds {
            super::FileRole::Added
        } else {
            super::FileRole::Patch
        }
    }

    /// The file an engine error at `path` points into: the merged-directory
    /// member it names, else the only (or first) file.
    pub(crate) fn file_for<'a, T>(
        files: &'a BTreeMap<String, T>,
        error: &PatchError,
    ) -> Option<&'a T> {
        let named = error.path.iter().find_map(|s| match s {
            crate::error::Seg::File(f) => files.get(f),
            _ => None,
        });
        named.or_else(|| files.values().next())
    }

    /// The base wire form, once every base file was read.
    pub(crate) fn base_wire(&self, layout: Layout) -> Option<DocWire> {
        match layout {
            Layout::File => self
                .base
                .get("")
                .and_then(|b| b.value.clone())
                .map(DocWire::File),
            Layout::Dir => self
                .base
                .iter()
                .map(|(m, b)| b.value.clone().map(|v| (m.clone(), v)))
                .collect::<Option<BTreeMap<_, _>>>()
                .map(DocWire::Dir),
        }
    }
}

/// What composing one document needs from the mount.
pub(crate) struct ComposeCx<'a> {
    pub(crate) name: &'a str,
    pub(crate) spec: &'a DocSpec,
    pub(crate) bindings: Vec<&'a Binding>,
    /// Capabilities each layer holds (index = layer).
    pub(crate) caps: &'a [BTreeSet<String>],
    /// Pack ids (index = layer).
    pub(crate) ids: &'a [PackId],
    /// Asset layering as each layer saw it (index = layer).
    pub(crate) assets: &'a dyn Fn(usize) -> BTreeMap<RelPath, usize>,
    pub(crate) sources: &'a SourceMap,
}

/// Where a composition stopped.
pub(crate) struct Failed {
    pub(crate) error: KitPackError,
    pub(crate) layer: usize,
}

/// Decodes the base (or the first pack's whole file, for a member a pack
/// added) and applies every layer, recording writes as overlay position
/// `layer - 1`.
pub(crate) fn compose<R: Recorder>(
    cx: &ComposeCx<'_>,
    state: &DocState,
    history: &mut History,
    rec: &mut R,
    conflicts: &mut Vec<Conflict>,
) -> Result<Node, Failed> {
    let failed = |layer: usize| move |error| Failed { error, layer };
    let mut layers = state.patches.iter();
    let mut node = if state.base.is_empty() {
        let Some(first) = layers.next().filter(|l| l.adds) else {
            return Err(Failed {
                error: KitPackError::from(KitPackErrorKind::UnknownDoc {
                    doc: cx.name.to_owned(),
                }),
                layer: 0,
            });
        };
        add_layer(cx, state, first, rec).map_err(failed(first.layer))?
    } else {
        let Some(wire) = state.base_wire(cx.spec.layout) else {
            return Err(Failed {
                error: KitPackError::from(KitPackErrorKind::UnknownDoc {
                    doc: cx.name.to_owned(),
                }),
                layer: 0,
            });
        };
        decode_doc(cx.spec, &wire).map_err(|e| {
            let file = DocState::file_for(&state.base, &e).and_then(|b| b.file);
            let error = match file {
                Some(file) => KitPackError::patch(cx.sources, file, &e),
                None => KitPackError::from(KitPackErrorKind::Patch(e.kind)),
            };
            Failed { error, layer: 0 }
        })?
    };
    for layer in layers {
        if layer.adds {
            node = add_layer(cx, state, layer, rec).map_err(failed(layer.layer))?;
        } else {
            apply_layer(cx, layer, &mut node, history, rec, conflicts)
                .map_err(failed(layer.layer))?;
        }
    }
    Ok(node)
}

/// A layer that adds the document: its whole file, recorded as one
/// addition at the document root, so a second pack adding it without
/// ordering itself after the first is an unordered conflict.
fn add_layer<R: Recorder>(
    cx: &ComposeCx<'_>,
    state: &DocState,
    layer: &LayerPatch,
    rec: &mut R,
) -> Result<Node, KitPackError> {
    let adder = state.unordered_adder(layer.layer).map(|l| &cx.ids[l]);
    let node = added(
        cx.spec,
        &cx.bindings,
        layer,
        &cx.caps[layer.layer],
        adder,
        cx.sources,
    )?;
    if R::ENABLED {
        let mod_ix = u32::try_from(layer.layer - 1).unwrap_or(u32::MAX);
        rec.write(mod_ix, &[SegRef::Doc(cx.name)], Op::Add, Some(&node));
    }
    Ok(node)
}

/// A mod-added family member: the layer's one file decoded whole as a
/// value the mod writes ([`decode_added`]), with no record for a
/// shorthand to expand against. When `adder` (see
/// [`DocState::unordered_adder`]) added it first, a failure says the file
/// was read as a new member for want of a load order.
pub(crate) fn added(
    spec: &DocSpec,
    bindings: &[&Binding],
    layer: &LayerPatch,
    caps: &BTreeSet<String>,
    adder: Option<&PackId>,
    sources: &SourceMap,
) -> Result<Node, KitPackError> {
    whole_member(spec, bindings, layer, caps, sources).map_err(|e| match adder {
        Some(added_by) => KitPackError {
            kind: Box::new(KitPackErrorKind::UnorderedMemberPatch {
                added_by: added_by.clone(),
                cause: e.kind,
            }),
            ..e
        },
        None => e,
    })
}

fn whole_member(
    spec: &DocSpec,
    bindings: &[&Binding],
    layer: &LayerPatch,
    caps: &BTreeSet<String>,
    sources: &SourceMap,
) -> Result<Node, KitPackError> {
    let Some(file) = layer.files.values().next() else {
        return Err(KitPackErrorKind::Patch(PatchErrorKind::SparseOnAbsent).into());
    };
    for binding in bindings.iter().filter(|b| b.fields.is_none()) {
        let keys = binding.codec.keys();
        if let Some(key) = keys.iter().find(|k| file.value.get(**k).is_some()) {
            let kind = KitPackErrorKind::ShorthandWithoutBase {
                codec: binding.codec.name(),
            };
            let at = locate(sources, file.file, JsonPointer::root().child(*key));
            return Err(KitPackError::new(kind, Some(at)));
        }
    }
    decode_added(spec, &file.value, caps).map_err(|e| KitPackError::patch(sources, file.file, &e))
}

fn apply_layer<R: Recorder>(
    cx: &ComposeCx<'_>,
    layer: &LayerPatch,
    node: &mut Node,
    history: &mut History,
    rec: &mut R,
    conflicts: &mut Vec<Conflict>,
) -> Result<(), KitPackError> {
    let caps = &cx.caps[layer.layer];
    let mut values: BTreeMap<String, Value> = layer
        .files
        .iter()
        .map(|(m, f)| (m.clone(), f.value.clone()))
        .collect();
    if !cx.bindings.is_empty() {
        let assets = (cx.assets)(layer.layer);
        let layer_cx = LayerCx {
            doc: cx.name,
            spec: cx.spec,
            layer: layer.layer,
            caps,
            assets: &assets,
        };
        shorthand::expand(&layer_cx, &cx.bindings, node, &mut values).map_err(|f| {
            let file = layer.files.get(&f.member).map(|p| p.file);
            let at = file.map(|file| locate(cx.sources, file, f.pointer));
            KitPackError::new(*f.kind, at)
        })?;
    }
    let wire = wire_of(cx.spec.layout, values);
    let located = |e: PatchError| located(cx.sources, &cx.spec.root, layer, e);
    let parsed = parse_doc_patch(cx.spec, &wire, caps).map_err(located)?;
    let mut apply_cx = ApplyCx {
        mod_ix: u32::try_from(layer.layer - 1).unwrap_or(u32::MAX),
        caps,
        home: None,
        history,
        rec,
        conflicts,
        path: vec![SegRef::Doc(cx.name)],
    };
    apply_doc(cx.spec, node, &parsed, &mut apply_cx).map_err(located)
}

/// An engine error in one of `layer`'s patch files, located where that file
/// spells its path (the merged-directory member it names, else the first).
pub(crate) fn located(
    sources: &SourceMap,
    root: &Ty,
    layer: &LayerPatch,
    error: PatchError,
) -> KitPackError {
    match DocState::file_for(&layer.files, &error) {
        Some(f) => patch_error(sources, root, f.file, &f.value, &error),
        None => KitPackErrorKind::Patch(error.kind).into(),
    }
}

/// The engine's wire form for one layer's patch values.
pub(crate) fn wire_of(layout: Layout, mut values: BTreeMap<String, Value>) -> DocWire {
    match layout {
        Layout::File => DocWire::File(values.remove("").unwrap_or(Value::Null)),
        Layout::Dir => DocWire::Dir(values),
    }
}

/// Shape-checks one layer's patch without a base: everything but codec
/// keys at their bound sites, which need the record they expand against.
/// Returns the patch as parsed without them.
pub(crate) fn shape_check(
    spec: &DocSpec,
    bindings: &[&Binding],
    layer: &LayerPatch,
    caps: &BTreeSet<String>,
    sources: &SourceMap,
) -> Result<DocPatch, KitPackError> {
    let values = layer
        .files
        .iter()
        .map(|(m, f)| {
            let mut v = f.value.clone();
            for b in bindings {
                strip_site(&mut v, b);
            }
            (m.clone(), v)
        })
        .collect();
    parse_doc_patch(spec, &wire_of(spec.layout, values), caps)
        .map_err(|e| located(sources, &spec.root, layer, e))
}

/// Removes `binding`'s keys where its codec reads them: the root object,
/// or each record edit of the bound table.
fn strip_site(v: &mut Value, binding: &Binding) {
    let keys = binding.codec.keys();
    let strip = |m: &mut serde_json::Map<String, Value>| {
        for k in keys {
            m.remove(*k);
        }
    };
    match &binding.fields {
        None => {
            if let Value::Object(m) = v {
                strip(m);
            }
        }
        Some(fields) => {
            let mut table = Some(v);
            for f in fields {
                table = table.and_then(|t| t.get_mut(f.as_str()));
            }
            if let Some(Value::Object(records)) = table {
                for (name, record) in records.iter_mut() {
                    if let (false, Value::Object(m)) = (name.starts_with('$'), record) {
                        strip(m);
                    }
                }
            }
        }
    }
}
