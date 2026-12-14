//! Packs, mods, load order, and composition of a mod set onto a base pack.

use crate::apply::{ApplyCx, History, apply, apply_table};
use crate::diff::{diff, diff_dir};
use crate::error::{Expected, PatchError, PatchErrorKind, Result, Seg, SegRef};
use crate::node::Node;
use crate::patch::{PCx, Patch, parse, parse_table, table_to_json, to_json};
use crate::provenance::{Conflict, Ledger, Off, Recorder};
use crate::ty::{DocSpec, Extras, Layout, PackSpec, Ty};
use crate::wire::{Cx, Mode, decode, decode_dir, encode, encode_dir};
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};

/// One document on the wire.
#[derive(Debug, Clone, PartialEq)]
pub enum DocWire {
    /// One JSON file.
    File(Value),
    /// Files of a merged directory, by name.
    Dir(BTreeMap<String, Value>),
}

/// A decoded pack.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Pack {
    /// Documents by name.
    pub docs: BTreeMap<String, Node>,
}

/// A parsed document patch.
#[derive(Debug, Clone, PartialEq)]
pub enum DocPatch {
    /// Patch of a one-file document.
    File(Patch),
    /// Table patches of a merged directory, by patch file name.
    Dir(BTreeMap<String, crate::patch::TablePatch>),
}

fn dir_table(doc: &DocSpec) -> Result<&crate::ty::TableSpec> {
    match (&doc.root, doc.layout) {
        (Ty::Table(t), Layout::Dir) => Ok(t),
        _ => Err(PatchErrorKind::WrongType(Expected::Object).into()),
    }
}

/// Decodes one single-file document from a borrowed JSON value.
pub(crate) fn decode_file(doc: &DocSpec, v: &Value) -> Result<Node> {
    let cx = Cx {
        floats: doc.floats,
        mode: Mode::Base,
        extras: doc.extras,
    };
    match doc.layout {
        Layout::File => decode(&doc.root, v, &cx),
        Layout::Dir => Err(PatchErrorKind::WrongType(Expected::Object).into()),
    }
}

/// Decodes one document.
///
/// # Errors
///
/// Malformed base data, or a wire form that does not match the layout.
pub fn decode_doc(doc: &DocSpec, wire: &DocWire) -> Result<Node> {
    match (doc.layout, wire) {
        (Layout::File, DocWire::File(v)) => decode_file(doc, v),
        (Layout::Dir, DocWire::Dir(files)) => {
            let cx = Cx {
                floats: doc.floats,
                mode: Mode::Base,
                extras: doc.extras,
            };
            decode_dir(dir_table(doc)?, files, &cx)
        }
        _ => Err(PatchErrorKind::WrongType(Expected::Object).into()),
    }
}

/// Decodes a whole document a mod adds (a new member of an open family)
/// as a complete value written by a patch: fields the mod may not write
/// are refused, and those it cannot write start at their default.
pub(crate) fn decode_added(doc: &DocSpec, v: &Value, caps: &BTreeSet<String>) -> Result<Node> {
    let cx = Cx {
        floats: doc.floats,
        mode: Mode::Patch(caps),
        extras: Extras::Refuse,
    };
    let mut node = decode(&doc.root, v, &cx)?;
    crate::apply::carry(&doc.root, None, &mut node, caps)?;
    Ok(node)
}

/// Encodes one document.
#[must_use]
pub fn encode_doc(doc: &DocSpec, node: &Node) -> DocWire {
    match (doc.layout, &doc.root, node) {
        (Layout::Dir, Ty::Table(t), Node::Table(table)) => DocWire::Dir(encode_dir(t, table)),
        _ => DocWire::File(encode(&doc.root, node)),
    }
}

/// Decodes every document of a pack.
///
/// # Errors
///
/// The first malformed document, at `Seg::Doc`.
pub fn decode_pack(spec: &PackSpec, wire: &BTreeMap<String, DocWire>) -> Result<Pack> {
    let mut docs = BTreeMap::new();
    for (name, doc) in &spec.docs {
        if let Some(w) = wire.get(name) {
            let node = decode_doc(doc, w).map_err(|e| e.at(Seg::Doc(name.clone())))?;
            docs.insert(name.clone(), node);
        }
    }
    Ok(Pack { docs })
}

/// Parses one document patch.
///
/// # Errors
///
/// The first shape violation.
pub fn parse_doc_patch(doc: &DocSpec, wire: &DocWire, caps: &BTreeSet<String>) -> Result<DocPatch> {
    let cx = PCx {
        floats: doc.floats,
        caps,
    };
    match (doc.layout, wire) {
        (Layout::File, DocWire::File(v)) => parse(&doc.root, v, &cx).map(DocPatch::File),
        (Layout::Dir, DocWire::Dir(files)) => {
            let t = dir_table(doc)?;
            let mut out = BTreeMap::new();
            // As in base data, a key belongs to one file of the directory:
            // two files of one patch naming it would be last-one-wins.
            let mut holder: BTreeMap<crate::key::Key, &String> = BTreeMap::new();
            for (file, v) in files {
                let at = |e: PatchError| e.at(Seg::File(file.clone()));
                let obj = v
                    .as_object()
                    .ok_or_else(|| at(PatchErrorKind::WrongType(Expected::Object).into()))?;
                let tp = parse_table(t, obj, &cx).map_err(at)?;
                let keys: BTreeSet<_> = tp
                    .edits
                    .keys()
                    .chain(tp.add.keys())
                    .chain(&tp.delete)
                    .collect();
                for key in keys {
                    if let Some(first) = holder.insert(key.clone(), file) {
                        let kind = PatchErrorKind::DuplicateKeyAcrossFiles(first.clone());
                        let e = if tp.add.contains_key(key) {
                            PatchError::new(kind)
                                .at(Seg::Key(key.clone()))
                                .at(Seg::Directive("$add"))
                        } else if tp.delete.contains(key) {
                            PatchError::new(kind).at(Seg::Directive("$delete"))
                        } else {
                            PatchError::new(kind).at(Seg::Key(key.clone()))
                        };
                        return Err(at(e));
                    }
                }
                out.insert(file.clone(), tp);
            }
            Ok(DocPatch::Dir(out))
        }
        _ => Err(PatchErrorKind::WrongType(Expected::Object).into()),
    }
}

/// The canonical wire form of a document patch.
#[must_use]
pub fn doc_patch_to_wire(doc: &DocSpec, p: &DocPatch) -> DocWire {
    match (p, &doc.root) {
        (DocPatch::File(p), root) => DocWire::File(to_json(root, p)),
        (DocPatch::Dir(files), Ty::Table(t)) => DocWire::Dir(
            files
                .iter()
                .map(|(f, tp)| (f.clone(), table_to_json(t, tp)))
                .collect(),
        ),
        (DocPatch::Dir(_), _) => DocWire::Dir(BTreeMap::new()),
    }
}

/// The document patch turning `base` into `x`.
///
/// # Errors
///
/// See [`crate::diff::diff`].
pub fn diff_doc(
    doc: &DocSpec,
    base: &Node,
    x: &Node,
    caps: &BTreeSet<String>,
) -> Result<Option<DocPatch>> {
    match (doc.layout, &doc.root, base, x) {
        (Layout::Dir, Ty::Table(t), Node::Table(b), Node::Table(e)) => {
            let files = diff_dir(t, b, e, caps)?;
            Ok((!files.is_empty()).then_some(DocPatch::Dir(files)))
        }
        _ => Ok(diff(&doc.root, base, x, caps)?.map(DocPatch::File)),
    }
}

/// Applies a parsed document patch in place.
///
/// # Errors
///
/// See [`crate::apply::apply`].
pub fn apply_doc<'p, R: Recorder>(
    doc: &DocSpec,
    node: &mut Node,
    p: &'p DocPatch,
    cx: &mut ApplyCx<'p, '_, R>,
) -> Result<()> {
    match p {
        DocPatch::File(p) => apply(&doc.root, node, p, cx),
        DocPatch::Dir(files) => {
            let t = dir_table(doc)?;
            for (file, tp) in files {
                cx.home = Some(file);
                apply_table(t, node, tp, cx).map_err(|e| e.at(Seg::File(file.clone())))?;
            }
            cx.home = None;
            Ok(())
        }
    }
}

/// One mod: its patches and what it declares.
#[derive(Debug, Clone, PartialEq)]
pub struct ModInput {
    /// Unique id.
    pub id: String,
    /// Ids of mods it depends on (and therefore loads after).
    pub depends: Vec<String>,
    /// Capabilities it needs the host to provide.
    pub requires: Vec<String>,
    /// Patches by document name.
    pub patches: BTreeMap<String, DocWire>,
}

/// Why a mod set could not compose.
///
/// New kinds may come in a minor release, so a match outside this crate
/// needs a wildcard arm; one naming every kind does not compile:
#[doc = concat!("```compile_fail,E0004\n", include_str!("non_exhaustive/compose_error.rs"), "```")]
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum ComposeError {
    /// Two mods share an id.
    DuplicateModId(String),
    /// A dependency names no mod in the set.
    MissingDependency {
        /// The mod.
        id: String,
        /// The missing dependency.
        dependency: String,
    },
    /// Dependencies form a cycle among these mods.
    DependencyCycle(Vec<String>),
    /// A mod needs a capability the host does not provide.
    MissingHostCapability {
        /// The mod.
        id: String,
        /// The capability.
        capability: String,
    },
    /// A mod patches a document the spec does not declare.
    UnknownDoc {
        /// The mod.
        id: String,
        /// The document.
        doc: String,
    },
    /// A patch failed to parse or apply.
    Patch {
        /// The mod.
        id: String,
        /// The failure.
        error: PatchError,
    },
}

/// Load order: a topological sort of dependencies, ties broken by mod id, so
/// the order never depends on how the mod list was given.
///
/// Returns indices into `mods`, and `reach[later][earlier]` by load position.
///
/// # Errors
///
/// Duplicate ids, missing dependencies, or cycles.
pub fn load_order(mods: &[ModInput]) -> Result<(Vec<usize>, Vec<Vec<bool>>), ComposeError> {
    let mut by_id = BTreeMap::new();
    for (i, m) in mods.iter().enumerate() {
        if by_id.insert(m.id.as_str(), i).is_some() {
            return Err(ComposeError::DuplicateModId(m.id.clone()));
        }
    }
    let mut deps: Vec<BTreeSet<usize>> = Vec::with_capacity(mods.len());
    for m in mods {
        let mut set = BTreeSet::new();
        for d in &m.depends {
            let Some(&j) = by_id.get(d.as_str()) else {
                return Err(ComposeError::MissingDependency {
                    id: m.id.clone(),
                    dependency: d.clone(),
                });
            };
            set.insert(j);
        }
        deps.push(set);
    }
    let mut order = Vec::with_capacity(mods.len());
    let mut done = vec![false; mods.len()];
    while order.len() < mods.len() {
        let next = by_id
            .iter()
            .map(|(_, &i)| i)
            .find(|&i| !done[i] && deps[i].iter().all(|&d| done[d]));
        let Some(i) = next else {
            let stuck = by_id
                .iter()
                .filter(|(_, i)| !done[**i])
                .map(|(id, _)| (*id).to_owned())
                .collect();
            return Err(ComposeError::DependencyCycle(stuck));
        };
        done[i] = true;
        order.push(i);
    }
    let pos: Vec<usize> = {
        let mut pos = vec![0; mods.len()];
        for (p, &i) in order.iter().enumerate() {
            pos[i] = p;
        }
        pos
    };
    let mut reach = vec![vec![false; mods.len()]; mods.len()];
    for (p, &i) in order.iter().enumerate() {
        for &d in &deps[i] {
            let dp = pos[d];
            reach[p][dp] = true;
            let inherited = reach[dp].clone();
            for (q, r) in inherited.into_iter().enumerate() {
                reach[p][q] |= r;
            }
        }
    }
    Ok((order, reach))
}

/// Provenance setting for [`compose`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Provenance {
    /// No ledger; only the always-on semantic history.
    Off,
    /// Full write ledger and conflict classification.
    On,
}

/// A composed pack and its report.
#[derive(Debug, Clone)]
pub struct Composed {
    /// The result.
    pub pack: Pack,
    /// Mod ids in load order (conflict positions index this).
    pub order: Vec<String>,
    /// Every classified conflict, sorted.
    pub conflicts: Vec<Conflict>,
    /// Semantic history.
    pub history: History,
    /// The write ledger, when provenance was on.
    pub ledger: Option<Ledger>,
}

/// Applies `mods` onto `pack` in place, in `order`, recording into `rec`.
///
/// # Errors
///
/// The first mod whose patch fails; `pack` may then be partly patched.
#[allow(clippy::too_many_arguments)]
pub fn apply_mods<R: Recorder>(
    spec: &PackSpec,
    pack: &mut Pack,
    mods: &[ModInput],
    order: &[usize],
    host_caps: &BTreeSet<String>,
    rec: &mut R,
    history: &mut History,
    conflicts: &mut Vec<Conflict>,
) -> Result<(), ComposeError> {
    for (pos, &i) in order.iter().enumerate() {
        let m = &mods[i];
        let mut caps = BTreeSet::new();
        for c in &m.requires {
            if !host_caps.contains(c) {
                return Err(ComposeError::MissingHostCapability {
                    id: m.id.clone(),
                    capability: c.clone(),
                });
            }
            caps.insert(c.clone());
        }
        let fail = |error: PatchError| ComposeError::Patch {
            id: m.id.clone(),
            error,
        };
        for (doc_name, wire) in &m.patches {
            let Some(doc) = spec.docs.get(doc_name) else {
                return Err(ComposeError::UnknownDoc {
                    id: m.id.clone(),
                    doc: doc_name.clone(),
                });
            };
            let at = |e: PatchError| fail(e.at(Seg::Doc(doc_name.clone())));
            let parsed = parse_doc_patch(doc, wire, &caps).map_err(at)?;
            let node = pack
                .docs
                .get_mut(doc_name)
                .ok_or_else(|| at(PatchErrorKind::SparseOnAbsent.into()))?;
            let mut cx = ApplyCx {
                mod_ix: u32::try_from(pos).unwrap_or(u32::MAX),
                caps: &caps,
                home: None,
                history: &mut *history,
                rec: &mut *rec,
                conflicts: &mut *conflicts,
                path: vec![SegRef::Doc(doc_name)],
            };
            apply_doc(doc, node, &parsed, &mut cx).map_err(at)?;
        }
    }
    Ok(())
}

/// Composes `mods` onto a copy of `base`.
///
/// # Errors
///
/// Load-order problems, missing capabilities, or a failing patch.
pub fn compose(
    spec: &PackSpec,
    base: &Pack,
    mods: &[ModInput],
    host_caps: &BTreeSet<String>,
    provenance: Provenance,
) -> Result<Composed, ComposeError> {
    let (order, reach) = load_order(mods)?;
    let mut pack = base.clone();
    let mut history = History::default();
    let mut conflicts = Vec::new();
    let ledger = match provenance {
        Provenance::Off => {
            apply_mods(
                spec,
                &mut pack,
                mods,
                &order,
                host_caps,
                &mut Off,
                &mut history,
                &mut conflicts,
            )?;
            None
        }
        Provenance::On => {
            let mut ledger = Ledger::new(reach);
            apply_mods(
                spec,
                &mut pack,
                mods,
                &order,
                host_caps,
                &mut ledger,
                &mut history,
                &mut conflicts,
            )?;
            conflicts.append(&mut ledger.conflicts);
            Some(ledger)
        }
    };
    conflicts.sort();
    conflicts.dedup();
    Ok(Composed {
        pack,
        order: order.iter().map(|&i| mods[i].id.clone()).collect(),
        conflicts,
        history,
        ledger,
    })
}
