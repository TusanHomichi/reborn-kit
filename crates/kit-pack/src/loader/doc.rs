//! One document's files across the load order, and its composition: decode
//! the root's base files, then apply each overlay layer's patch in order.
//! Mount, lazy requests and hot reload all compose through [`compose`].

use super::locate::patch_error;
use super::shorthand::{self, LayerCx};
use crate::apply::{ApplyCx, History};
use crate::compose::{
    DocPatch, DocWire, apply_doc, decode_added, decode_doc, decode_file, encode_doc,
    parse_doc_patch,
};
use crate::content::{Binding, Load};
use crate::error::{PatchError, PatchErrorKind, SegRef};
use crate::manifest::PackId;
use crate::node::Node;
use crate::provenance::{Conflict, Op, Recorder};
use crate::report::{KitPackError, KitPackErrorKind, locate};
use crate::source::RelPath;
use crate::ty::{DocSpec, Layout, Ty};
use crate::wire::encode;
use kit_diag::{DecodeErrorKind, FileId, SourceMap};
use serde::de::DeserializeOwned;
use serde_json::Value;
use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Arc, OnceLock};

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

/// Parsed or compacted contents of one root base file.
#[derive(Debug, Clone)]
pub(crate) enum BaseData {
    /// Not yet read from the root pack.
    Unread,
    /// Full parsed JSON value (non-compact docs, or in-flight during compose).
    Value(Value),
    /// Lossless canonical JSON snapshot of the validated base value.
    Compact(Arc<str>),
}

/// One base file of the root.
#[derive(Debug, Clone)]
pub(crate) struct BaseFile {
    pub(crate) path: RelPath,
    pub(crate) file: Option<FileId>,
    pub(crate) data: BaseData,
}

impl BaseFile {
    pub(crate) fn unread(path: RelPath) -> Self {
        Self {
            path,
            file: None,
            data: BaseData::Unread,
        }
    }

    pub(crate) fn is_unread(&self) -> bool {
        matches!(self.data, BaseData::Unread)
    }

    /// Borrows a retained base value or decodes a compact snapshot ephemerally.
    pub(crate) fn value(&self) -> Option<Cow<'_, Value>> {
        match &self.data {
            BaseData::Unread => None,
            BaseData::Value(v) => Some(Cow::Borrowed(v)),
            BaseData::Compact(raw) => Some(Cow::Owned(decode_snapshot(raw))),
        }
    }

    /// Replaces a full parsed value with its canonical compact JSON snapshot.
    pub(crate) fn compact(&mut self) {
        if let BaseData::Value(v) = &self.data {
            self.data = BaseData::Compact(encode_snapshot(v));
        }
    }
}

fn encode_snapshot(value: &Value) -> Arc<str> {
    serde_json::to_string(value)
        .expect("serde_json::Value serializes to JSON")
        .into()
}

fn decode_snapshot(raw: &str) -> Value {
    serde_json::from_str(raw).unwrap_or_else(|_| {
        kit_diag::parse(FileId::SYNTHETIC, raw)
            .expect("compact snapshot is valid JSON")
            .to_value()
    })
}

/// Composed state of one document.
#[derive(Debug, Clone)]
pub(crate) enum DocComposed {
    /// Not yet composed (a lazy document before its first request).
    Pending,
    /// Composed tree of a document without compact storage.
    Node(Node),
    /// One validated wire snapshot. Patched and added members retain their
    /// composed node, since they cannot be reconstructed from a base file.
    /// Root-only members populate the cache on first borrow.
    Compact {
        wire: Arc<str>,
        via_value: bool,
        cache: Arc<OnceLock<Node>>,
    },
}

impl DocComposed {
    pub(crate) fn is_composed(&self) -> bool {
        !matches!(self, Self::Pending)
    }

    pub(crate) fn as_node(&self) -> Option<&Node> {
        match self {
            Self::Node(n) => Some(n),
            Self::Pending | Self::Compact { .. } => None,
        }
    }

    pub(crate) fn take_node(&mut self) -> Option<Node> {
        match std::mem::replace(self, Self::Pending) {
            Self::Node(n) => Some(n),
            other => {
                *self = other;
                None
            }
        }
    }

    pub(crate) fn clear(&mut self) -> bool {
        !matches!(std::mem::replace(self, Self::Pending), Self::Pending)
    }
}

/// A composed wire value can be deeper than any input if a shorthand
/// expands near the input depth limit. Keep such a tree directly instead
/// of feeding its output through the input parser again.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum WirePlan {
    Stream,
    ViaValue,
    KeepNode,
}

fn wire_plan(value: &Value, depth: usize) -> WirePlan {
    // Count each container when entering it, including an empty one.
    if depth + 1 >= kit_diag::MAX_DEPTH && (value.is_array() || value.is_object()) {
        return WirePlan::KeepNode;
    }
    let visit = |child| wire_plan(child, depth + 1);
    match value {
        Value::Array(values) => values.iter().map(visit).max().unwrap_or(WirePlan::Stream),
        Value::Object(values) => values.values().map(visit).max().unwrap_or(WirePlan::Stream),
        // A decimal round-tripping an f64 may lie on the other side of
        // an f32 midpoint. Keep the same f64 -> f32 conversion as from_value.
        Value::Number(n) if n.is_f64() && n.as_f64().is_some_and(|x| f64::from(x as f32) != x) => {
            WirePlan::ViaValue
        }
        _ => WirePlan::Stream,
    }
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
    /// Byte changes across the patches that composed this document.
    pub(super) budget_changes: Vec<super::budget::Change>,
    /// The composed document, once composed.
    pub(crate) composed: DocComposed,
}

impl DocState {
    pub(crate) fn new(spec: &str, load: Load) -> Self {
        Self {
            spec: spec.to_owned(),
            load,
            base: BTreeMap::new(),
            patches: Vec::new(),
            composed: DocComposed::Pending,
            budget_changes: Vec::new(),
        }
    }

    pub(crate) fn is_composed(&self) -> bool {
        self.composed.is_composed()
    }

    /// Recreate an unpatched, already validated member from its immutable snapshot.
    fn base_node(&self, spec: &DocSpec) -> Node {
        let value = self.base[""]
            .value()
            .expect("compact member has a base file");
        decode_file(spec, &value).expect("compact member passed schema validation at composition")
    }

    /// Retain the tree only when a caller needs to borrow it from the content.
    pub(super) fn composed_node(&self, spec: &DocSpec) -> Option<&Node> {
        match &self.composed {
            DocComposed::Pending => None,
            DocComposed::Node(node) => Some(node),
            DocComposed::Compact { cache, .. } => Some(cache.get_or_init(|| self.base_node(spec))),
        }
    }

    /// Reference checks need one member at a time. Reuse an existing tree when
    /// available and drop a new one as soon as the call ends.
    pub(super) fn view(&self, spec: &DocSpec) -> Option<Cow<'_, Node>> {
        match &self.composed {
            DocComposed::Pending => None,
            DocComposed::Node(node) => Some(Cow::Borrowed(node)),
            DocComposed::Compact { cache, .. } => Some(match cache.get() {
                Some(node) => Cow::Borrowed(node),
                None => Cow::Owned(self.base_node(spec)),
            }),
        }
    }

    /// Preserve the input for future patching even when the wire form
    /// normalizes a set, sorts a table, or rounds a number past an f32 bound.
    /// A compact family member is always a single file.
    pub(super) fn compact(&mut self, spec: &DocSpec, node: Node) -> DocComposed {
        let value = encode(&spec.root, &node);
        let plan = wire_plan(&value, 0);
        if plan == WirePlan::KeepNode {
            if let Some(base) = self.base.get_mut("") {
                base.compact();
            }
            return DocComposed::Node(node);
        }
        let wire = encode_snapshot(&value);
        let cache = if self.patches.is_empty() && !self.base.is_empty() {
            OnceLock::new()
        } else {
            OnceLock::from(node)
        };
        if let Some(base) = self.base.get_mut("") {
            if matches!(&base.data, BaseData::Value(raw) if *raw == value) {
                base.data = BaseData::Compact(Arc::clone(&wire));
            } else {
                base.compact();
            }
        }
        DocComposed::Compact {
            wire,
            via_value: plan == WirePlan::ViaValue,
            cache: Arc::new(cache),
        }
    }

    /// Wire form of a composed document. Unpatched compact members parse their
    /// canonical wire snapshot ephemerally without rebuilding a [`Node`] tree.
    pub(super) fn wire_value(&self, spec: &DocSpec) -> Option<DocWire> {
        match &self.composed {
            DocComposed::Pending => None,
            DocComposed::Node(node) => Some(encode_doc(spec, node)),
            DocComposed::Compact { wire, .. } => Some(DocWire::File(decode_snapshot(wire))),
        }
    }

    /// Decode from the same wire form as `wire_value`, streaming a compact
    /// member without materializing another document tree.
    pub(super) fn decode_as<T: DeserializeOwned>(
        &self,
        doc: &str,
        spec: &DocSpec,
    ) -> Result<T, KitPackError> {
        if spec.layout != Layout::File {
            return Err(KitPackErrorKind::Decode(DecodeErrorKind::InvalidType {
                found: "merged directory".to_owned(),
                expected: "single-file document".to_owned(),
            })
            .into());
        }
        let result = match &self.composed {
            DocComposed::Pending => {
                return Err(KitPackErrorKind::UnknownDoc {
                    doc: doc.to_owned(),
                }
                .into());
            }
            DocComposed::Node(node) => serde_json::from_value(encode(&spec.root, node)),
            DocComposed::Compact {
                wire,
                via_value: true,
                ..
            } => serde_json::from_value(decode_snapshot(wire)),
            DocComposed::Compact { wire, .. } => serde_json::from_str(wire),
        };
        result.map_err(|e| KitPackErrorKind::Decode(DecodeErrorKind::Custom(e.to_string())).into())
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

    /// The merged-directory base wire form, once every base file was read.
    fn base_dir_wire(&self) -> Option<DocWire> {
        self.base
            .iter()
            .map(|(m, b)| b.value().map(|v| (m.clone(), v.into_owned())))
            .collect::<Option<BTreeMap<_, _>>>()
            .map(DocWire::Dir)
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
    mut observe: impl FnMut(usize, &Node),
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
        let node = add_layer(cx, state, first, rec).map_err(failed(first.layer))?;
        observe(first.layer, &node);
        node
    } else {
        let decoded = match cx.spec.layout {
            Layout::File => {
                let Some(value) = state.base.get("").and_then(BaseFile::value) else {
                    return Err(Failed {
                        error: KitPackError::from(KitPackErrorKind::UnknownDoc {
                            doc: cx.name.to_owned(),
                        }),
                        layer: 0,
                    });
                };
                decode_file(cx.spec, &value)
            }
            Layout::Dir => {
                let Some(wire) = state.base_dir_wire() else {
                    return Err(Failed {
                        error: KitPackError::from(KitPackErrorKind::UnknownDoc {
                            doc: cx.name.to_owned(),
                        }),
                        layer: 0,
                    });
                };
                decode_doc(cx.spec, &wire)
            }
        };
        let node = decoded.map_err(|e| {
            let file = DocState::file_for(&state.base, &e).and_then(|b| b.file);
            let error = match file {
                Some(file) => KitPackError::patch(cx.sources, file, &e),
                None => KitPackError::from(KitPackErrorKind::Patch(e.kind)),
            };
            Failed { error, layer: 0 }
        })?;
        observe(0, &node);
        node
    };
    for layer in layers {
        if layer.adds {
            node = add_layer(cx, state, layer, rec).map_err(failed(layer.layer))?;
        } else {
            apply_layer(cx, layer, &mut node, history, rec, conflicts)
                .map_err(failed(layer.layer))?;
        }
        observe(layer.layer, &node);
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
    if let Some((pointer, codec)) = shorthand::in_complete(&spec.root, bindings, &file.value) {
        let kind = KitPackErrorKind::ShorthandWithoutBase { codec };
        let at = locate(sources, file.file, pointer);
        return Err(KitPackError::new(kind, Some(at)));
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
    if !cx.bindings.is_empty() {
        // Run the same base-independent shape check lazy mount runs before
        // expanding any shorthand, so complete-value shorthands (`$replace`,
        // enclosing `$add`) and plain static shape errors fail before
        // base-dependent errors regardless of sibling key order or load mode.
        shape_check(cx.spec, &cx.bindings, layer, caps, cx.sources)?;
    }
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
/// keys at their bound sites, which need the record they expand against
/// (rows added with a shorthand leave the patch too). Returns the patch as
/// parsed without them.
pub(crate) fn shape_check(
    spec: &DocSpec,
    bindings: &[&Binding],
    layer: &LayerPatch,
    caps: &BTreeSet<String>,
    sources: &SourceMap,
) -> Result<DocPatch, KitPackError> {
    let mut values: BTreeMap<String, Value> = layer
        .files
        .iter()
        .map(|(m, f)| (m.clone(), f.value.clone()))
        .collect();
    shorthand::strip(spec, bindings, &mut values).map_err(|f| {
        let file = layer.files.get(&f.member).map(|p| p.file);
        let at = file.map(|file| locate(sources, file, f.pointer));
        KitPackError::new(*f.kind, at)
    })?;
    parse_doc_patch(spec, &wire_of(spec.layout, values), caps)
        .map_err(|e| located(sources, &spec.root, layer, e))
}
