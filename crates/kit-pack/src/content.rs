//! Where a game's documents live in a pack, and how they load.
//!
//! A [`ContentSpec`] wraps the type model ([`PackSpec`]) with one
//! [`Placement`] per document, a [`Load`] mode, shorthand codec bindings
//! and the extra overlay directories the game reads itself. It is built
//! through [`ContentSpecBuilder::build`], which rejects every inconsistency
//! before any pack loads, so the loader never meets a half-valid spec.

use crate::codec::ShorthandCodec;
use crate::compose::DocWire;
use crate::error::PatchErrorKind;
use crate::node::Node;
use crate::report::{KitPackError, KitPackErrorKind};
use crate::source::RelPath;
use crate::ty::{
    DocSpec, Layout, PackSpec, Rows, SpecError, StructTy, Ty, named_tables, validate_spec_with,
};
use kit_diag::{JsonPointer, Location};
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::sync::Arc;

/// Directory of document patches inside an overlay.
pub const PATCHES_DIR: &str = "patches";
/// Directory of replacement and new assets inside an overlay.
pub const ASSETS_DIR: &str = "assets";

/// Which files hold a document.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum Placement {
    /// One file at this pack path ([`Layout::File`]).
    File(RelPath),
    /// Every `*.<ext>` file under `dir`, merged into one map-object table
    /// ([`Layout::Dir`]); the same key in two files is an error.
    MergedDir {
        /// Pack-relative directory.
        dir: RelPath,
        /// File extension without the dot.
        ext: String,
    },
    /// Every `*.<ext>` file under `dir` is its own document of this spec
    /// ([`Layout::File`]), named by its pack path: a family such as one
    /// document per map.
    EachFile {
        /// Pack-relative directory.
        dir: RelPath,
        /// File extension without the dot.
        ext: String,
        /// Whether overlays may add members the root does not have
        /// ([`ContentSpecBuilder::open_family`]); closed by default.
        open: bool,
    },
}

/// When a document's base files are parsed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum Load {
    /// At mount; post-merge constraints see it.
    Eager,
    /// On first request ([`crate::loader::Content::doc`]). Its patches are
    /// still parsed and shape-checked at mount.
    Lazy,
}

/// Where a shorthand codec applies.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum Site {
    /// Record edits of the named table (codec keys sit beside row fields).
    Rows(String),
    /// The root struct of a one-file document or family.
    Root(String),
    /// Record edits of a table reached from `doc`'s root along `path`
    /// (through struct fields and enclosing tables' rows, including nullable
    /// values).
    NestedRows {
        /// Document or family name.
        doc: String,
        /// Path from the document root to the target table.
        path: Vec<SiteStep>,
    },
}

/// One step from a document root to a table whose rows carry a shorthand codec.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SiteStep {
    /// Descend into a struct field.
    Field(String),
    /// Descend into each row of an enclosing uniform table.
    Row,
}

/// One document's placement and load mode.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DocEntry {
    /// Where its files are.
    pub placement: Placement,
    /// When it loads.
    pub load: Load,
    /// Whether every root pack must supply it.
    pub required: bool,
    /// Whether patching it (or adding a member to it) changes only what the
    /// player sees, never game state: such a patch keeps vanilla saves
    /// ([`crate::saves::save_plan`]).
    pub presentation: bool,
}

/// A codec bound to a site, resolved against the spec.
#[derive(Clone)]
pub(crate) struct Binding {
    /// Document (or family) name.
    pub(crate) doc: String,
    /// Steps from the document root to the table whose record edits carry
    /// the codec's keys; `None` for a document root.
    pub(crate) path: Option<Vec<SiteStep>>,
    /// The codec.
    pub(crate) codec: Arc<dyn ShorthandCodec>,
}

impl Binding {
    /// Steps from the document root to the records whose patches carry the
    /// codec's keys: the bound table's rows, or the root itself.
    pub(crate) fn record_path(&self) -> Vec<SiteStep> {
        let mut steps = self.path.clone().unwrap_or_default();
        if self.path.is_some() {
            steps.push(SiteStep::Row);
        }
        steps
    }
}

/// Bindings with their record paths, for a walk from a document root that
/// the loader's shorthand expansion and the patch schema share.
pub(crate) struct Sites<'b>(Vec<(Vec<SiteStep>, &'b Binding)>);

impl<'b> Sites<'b> {
    pub(crate) fn new(bindings: impl IntoIterator<Item = &'b Binding>) -> Self {
        Self(bindings.into_iter().map(|b| (b.record_path(), b)).collect())
    }

    /// Every binding, as seen from the document root.
    pub(crate) fn root(&self) -> Vec<Here<'_>> {
        self.0
            .iter()
            .map(|(rest, binding)| Here { rest, binding })
            .collect()
    }
}

/// A binding still on its way: the steps left from here to its records.
#[derive(Clone, Copy)]
pub(crate) struct Here<'b> {
    pub(crate) rest: &'b [SiteStep],
    pub(crate) binding: &'b Binding,
}

/// The bindings whose records are here.
pub(crate) fn records<'a, 'b>(here: &'a [Here<'b>]) -> impl Iterator<Item = &'b Binding> + 'a {
    here.iter().filter(|h| h.rest.is_empty()).map(|h| h.binding)
}

/// Bindings whose next step is a struct field, grouped by that field.
pub(crate) fn by_field<'b>(here: &[Here<'b>]) -> BTreeMap<&'b str, Vec<Here<'b>>> {
    let mut out: BTreeMap<&str, Vec<Here<'_>>> = BTreeMap::new();
    for h in here {
        if let Some((SiteStep::Field(f), rest)) = h.rest.split_first() {
            out.entry(f.as_str()).or_default().push(Here {
                rest,
                binding: h.binding,
            });
        }
    }
    out
}

/// Bindings that step into a table's rows, with the steps after it.
pub(crate) fn into_rows<'b>(here: &[Here<'b>]) -> Vec<Here<'b>> {
    here.iter()
        .filter_map(|h| match h.rest.split_first() {
            Some((SiteStep::Row, rest)) => Some(Here {
                rest,
                binding: h.binding,
            }),
            _ => None,
        })
        .collect()
}

/// What a pack path is, in a game's layout.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Owner<'s> {
    /// Spec document name (the family name for [`Placement::EachFile`]).
    pub spec: &'s str,
    /// Document instance name (the pack path for a family member).
    pub doc: String,
    /// File name inside a merged directory, empty otherwise.
    pub member: String,
}

/// A consumer mistake in its content spec.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum ContentSpecError {
    /// The type model itself is invalid.
    Spec(SpecError),
    /// A document has no placement, or a placement names no document.
    Unplaced(String),
    /// A placement's layout disagrees with the document's.
    LayoutMismatch(String),
    /// A placement or extra directory path is not a valid pack path.
    BadPath(String),
    /// Two placements (or a placement and an extra directory) overlap.
    Overlap(String, String),
    /// A placement inside `patches/` or `assets/`.
    ReservedDir(String),
    /// A named table inside a lazy document (post-merge constraints and
    /// references only see eager documents).
    LazyNamedTable(String),
    /// A codec site names no table or document, a root that is not a
    /// one-file struct, or a path that does not end at a table of struct rows.
    BadSite(String),
    /// A codec key is also a record field.
    CodecKeyIsField(&'static str),
    /// A codec writes a field the record does not declare.
    CodecWritesUnknown(&'static str),
    /// Two codecs bound to the same records share a key, so which one reads
    /// it would depend on binding order.
    OverlappingCodecKeys(&'static str),
    /// Only a family ([`Placement::EachFile`]) can be opened to new members.
    NotAFamily(String),
    /// A builder call names no placed document.
    UnknownDoc(String),
    /// A family shares its name with a named table, so a reference to the
    /// name could mean either.
    AmbiguousRefTarget(String),
    /// Compact storage only applies to eagerly loaded families.
    CompactOnLazy(String),
}

impl fmt::Display for ContentSpecError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{self:?}")
    }
}

impl std::error::Error for ContentSpecError {}

/// A validated content spec.
#[derive(Clone)]
pub struct ContentSpec {
    pub(crate) pack: PackSpec,
    pub(crate) docs: BTreeMap<String, DocEntry>,
    pub(crate) codecs: Vec<Binding>,
    pub(crate) extra_dirs: Vec<RelPath>,
    pub(crate) eager: PackSpec,
    compact: BTreeSet<String>,
}

impl fmt::Debug for ContentSpec {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ContentSpec")
            .field("docs", &self.docs)
            .field("compact", &self.compact)
            .field("codecs", &self.codecs.len())
            .field("extra_dirs", &self.extra_dirs)
            .finish_non_exhaustive()
    }
}

/// Collects placements, codecs and extra directories for a [`PackSpec`].
pub struct ContentSpecBuilder {
    pack: PackSpec,
    docs: BTreeMap<String, Result<DocEntry, String>>,
    sites: Vec<(Site, Arc<dyn ShorthandCodec>)>,
    extra_dirs: Vec<Result<RelPath, String>>,
    open: Vec<String>,
    presentation: Vec<String>,
    compact: BTreeSet<String>,
}

impl ContentSpec {
    /// Starts a spec for `pack`.
    #[must_use]
    pub fn builder(pack: PackSpec) -> ContentSpecBuilder {
        ContentSpecBuilder {
            pack,
            docs: BTreeMap::new(),
            sites: Vec::new(),
            extra_dirs: Vec::new(),
            open: Vec::new(),
            presentation: Vec::new(),
            compact: BTreeSet::new(),
        }
    }

    /// The type model.
    #[must_use]
    pub fn pack(&self) -> &PackSpec {
        &self.pack
    }

    /// Placements by spec document name.
    #[must_use]
    pub fn docs(&self) -> &BTreeMap<String, DocEntry> {
        &self.docs
    }

    /// Extra overlay directories passed through for the game.
    #[must_use]
    pub fn extra_dirs(&self) -> &[RelPath] {
        &self.extra_dirs
    }

    /// The document owning pack path `path`, if any.
    #[must_use]
    pub fn owner(&self, path: &RelPath) -> Option<Owner<'_>> {
        self.docs.iter().find_map(|(name, entry)| {
            let owner = |doc: String, member: String| Owner {
                spec: name,
                doc,
                member,
            };
            match &entry.placement {
                Placement::File(p) => (p == path).then(|| owner(name.clone(), String::new())),
                Placement::MergedDir { dir, ext } => in_dir(path, dir, ext)
                    .map(|member| owner(name.clone(), member.as_str().to_owned())),
                Placement::EachFile { dir, ext, .. } => {
                    in_dir(path, dir, ext).map(|_| owner(path.as_str().to_owned(), String::new()))
                }
            }
        })
    }

    /// Whether `spec_doc` is a family overlays may add members to.
    #[must_use]
    pub fn is_open(&self, spec_doc: &str) -> bool {
        self.docs
            .get(spec_doc)
            .is_some_and(|e| matches!(e.placement, Placement::EachFile { open: true, .. }))
    }

    /// Whether `spec_doc` retains eager family members in compact form.
    #[must_use]
    pub fn is_compact(&self, spec_doc: &str) -> bool {
        self.compact.contains(spec_doc)
    }

    pub(crate) fn bindings(&self, spec_doc: &str) -> impl Iterator<Item = &Binding> {
        self.codecs.iter().filter(move |b| b.doc == spec_doc)
    }

    fn resolve_doc(&self, doc: &str, allow_family_spec: bool) -> Option<(&str, String, &DocSpec)> {
        if let Some((name, spec)) = self.pack.docs.get_key_value(doc) {
            if allow_family_spec || !matches!(self.docs[doc].placement, Placement::EachFile { .. })
            {
                return Some((name.as_str(), name.clone(), spec));
            }
            return None;
        }
        let path = RelPath::parse(doc).ok()?;
        let owner = self.owner(&path)?;
        (!matches!(self.docs[owner.spec].placement, Placement::MergedDir { .. }))
            .then(|| (owner.spec, owner.doc, &self.pack.docs[owner.spec]))
    }

    /// Sparse patch turning `base` into `edited` (`None` when equal), with
    /// bound codecs given first crack at encoding edits to their `writes()`
    /// fields via [`ShorthandCodec::encode`].
    ///
    /// `doc` accepts a spec document name for one-file or merged-directory
    /// documents, a one-file placement path, or a family member path
    /// (`maps/010.json`, passed as [`CodecCx::doc`](crate::codec::CodecCx::doc)).
    /// Bare family spec names are refused (`UnknownDoc`) so codecs always
    /// see the same `CodecCx::doc` the loader supplies.
    ///
    /// `layer` is the overlay layer index (`1` when exporting against a root
    /// pack alone; `n` when exporting above `n - 1` earlier overlays) and
    /// `assets` maps asset pack paths to the newest layer supplying them,
    /// matching [`CodecCx::layer`](crate::codec::CodecCx::layer) and
    /// [`CodecCx::assets`](crate::codec::CodecCx::assets).
    ///
    /// # Errors
    ///
    /// `doc` is not declared (or is a bare family spec name or merged-dir
    /// member path), or [`crate::compose::diff_doc`] cannot express the
    /// change.
    pub fn diff_doc(
        &self,
        doc: &str,
        base: &Node,
        edited: &Node,
        caps: &BTreeSet<String>,
        layer: usize,
        assets: &BTreeMap<RelPath, usize>,
    ) -> Result<Option<DocWire>, KitPackError> {
        let Some((spec_name, cx_doc, doc_spec)) = self.resolve_doc(doc, false) else {
            return Err(KitPackError::from(KitPackErrorKind::UnknownDoc {
                doc: doc.to_owned(),
            }));
        };
        let Some(patch) = crate::compose::diff_doc(doc_spec, base, edited, caps)
            .map_err(|e| KitPackError::from(KitPackErrorKind::Patch(e.kind)))?
        else {
            return Ok(None);
        };
        let mut wire = crate::compose::doc_patch_to_wire(doc_spec, &patch);
        let bindings: Vec<&Binding> = self.bindings(spec_name).collect();
        if !bindings.is_empty() {
            let cx = crate::loader::shorthand::EncodeCx {
                doc: &cx_doc,
                layer,
                assets,
            };
            crate::loader::shorthand::encode_wire(
                &cx,
                &doc_spec.root,
                &bindings,
                base,
                edited,
                &mut wire,
            );
        }
        Ok(Some(wire))
    }

    /// Writable wire form of a whole new document added to an open family.
    ///
    /// `doc` accepts the open-family spec name or a member path under it.
    /// Read-only and capability-gated fields matching their declared defaults
    /// are dropped cleanly; non-default unwritable fields and undeclared
    /// root extras are refused with
    /// [`PatchErrorKind::UnwritableChanged`]. If the only difference is
    /// a default omitted from the input, [`PatchErrorKind::MissingField`]
    /// points to where it belongs. Locations are synthetic since no file
    /// was read.
    ///
    /// This validates single-document wire decoding and declared defaults
    /// (`decode_added`) without shorthands; post-merge constraints
    /// (`min_rows`/`max_rows`, references, budgets, consumer rules) are
    /// checked when a pack loads or runs [`crate::loader::check`].
    ///
    /// # Errors
    ///
    /// `doc` is unknown (`UnknownDoc`), not an open family (`AddNotAllowed`),
    /// or `added` cannot be encoded as a mod-added document.
    pub fn added_doc(
        &self,
        doc: &str,
        added: &Node,
        caps: &BTreeSet<String>,
    ) -> Result<Value, KitPackError> {
        let Some((spec_name, _, doc_spec)) = self.resolve_doc(doc, true) else {
            return Err(KitPackError::from(KitPackErrorKind::UnknownDoc {
                doc: doc.to_owned(),
            }));
        };
        if !self.is_open(spec_name) {
            return Err(KitPackError::from(KitPackErrorKind::Patch(
                PatchErrorKind::AddNotAllowed,
            )));
        }
        // decode_added restores defaults and checks required fields. Doing
        // that first in diff::payload would discard the failed field's path.
        let ty = &doc_spec.root;
        let part = crate::apply::writable_part(ty, added, caps);
        let wire = crate::wire::encode(ty, &part);
        let located = |kind, pointer| {
            KitPackError::new(
                KitPackErrorKind::Patch(kind),
                Some(Location::synthetic(pointer)),
            )
        };
        let round_tripped = crate::compose::decode_added(doc_spec, &wire, caps).map_err(|e| {
            let original = crate::wire::encode(ty, added);
            // Locate the parent first. A missing field has no token of
            // its own, but a keyed row still has a wire array position.
            let mut pointer = crate::loader::locate::pointer_in(ty, &e.path, &original);
            if let PatchErrorKind::MissingField(name) = &e.kind {
                pointer = pointer.child(name.clone());
                // A supplied field stripped by writable_part is unwritable.
                if original.pointer(&pointer.to_string()).is_some() {
                    return located(PatchErrorKind::UnwritableChanged(name.clone()), pointer);
                }
            }
            located(e.kind, pointer)
        })?;
        if round_tripped != *added {
            let input = crate::wire::encode(ty, added);
            let restored = crate::wire::encode(ty, &round_tripped);
            let field =
                |p: &JsonPointer| p.tokens().last().cloned().unwrap_or_else(|| doc.to_owned());
            // Report values the author supplied before defaults introduced
            // by decoding, even when both occur in the same keyed array.
            if let Some(p) = changed_value(&input, &restored, JsonPointer::root()) {
                return Err(located(PatchErrorKind::UnwritableChanged(field(&p)), p));
            }
            if let Some(p) = changed_value(&restored, &input, JsonPointer::root()) {
                return Err(located(PatchErrorKind::MissingField(field(&p)), p));
            }
            // Internal table metadata can differ without a wire difference.
            return Err(located(
                PatchErrorKind::UnwritableChanged(doc.to_owned()),
                JsonPointer::root(),
            ));
        }
        Ok(wire)
    }
}

// Find the first value in `from` that changed or disappeared in `to`.
// Walking the wire arrays preserves row positions even when keys are sparse.
fn changed_value(from: &Value, to: &Value, path: JsonPointer) -> Option<JsonPointer> {
    match (from, to) {
        (Value::Object(a), Value::Object(b)) => {
            a.iter().find_map(|(key, value)| match b.get(key) {
                Some(other) if value == other => None,
                Some(other) => changed_value(value, other, path.child(key)),
                None => Some(path.child(key)),
            })
        }
        (Value::Array(a), Value::Array(b)) => {
            a.iter().enumerate().find_map(|(i, value)| match b.get(i) {
                Some(other) if value == other => None,
                Some(other) => changed_value(value, other, path.child(i.to_string())),
                None => Some(path.child(i.to_string())),
            })
        }
        _ => (from != to).then_some(path),
    }
}

fn in_dir(path: &RelPath, dir: &RelPath, ext: &str) -> Option<RelPath> {
    path.strip_dir(dir.as_str())
        .filter(|rest| rest.extension() == Some(ext))
}

impl ContentSpecBuilder {
    fn place(mut self, doc: &str, path: &str, f: impl FnOnce(RelPath) -> Placement) -> Self {
        let entry = RelPath::parse(path)
            .map(|p| DocEntry {
                placement: f(p),
                load: Load::Eager,
                required: true,
                presentation: false,
            })
            .map_err(|_| path.to_owned());
        self.docs.insert(doc.to_owned(), entry);
        self
    }

    /// Places `doc` in one file.
    #[must_use]
    pub fn file(self, doc: &str, path: &str) -> Self {
        self.place(doc, path, Placement::File)
    }

    /// Places `doc` as a merged directory of `*.<ext>` files.
    #[must_use]
    pub fn merged_dir(self, doc: &str, dir: &str, ext: &str) -> Self {
        self.place(doc, dir, |dir| Placement::MergedDir {
            dir,
            ext: ext.to_owned(),
        })
    }

    /// Places `doc` as a family: each `*.<ext>` file under `dir` is its own
    /// document.
    #[must_use]
    pub fn each_file(self, doc: &str, dir: &str, ext: &str) -> Self {
        self.place(doc, dir, |dir| Placement::EachFile {
            dir,
            ext: ext.to_owned(),
            open: false,
        })
    }

    /// Lets overlays add members to family `doc`: a file under
    /// `patches/<dir>/` with no root file of that name is a new document,
    /// decoded whole as a mod-written value (see `docs/DESIGN.md`). Families
    /// are closed unless opened.
    #[must_use]
    pub fn open_family(mut self, doc: &str) -> Self {
        self.open.push(doc.to_owned());
        self
    }

    /// Marks `doc` (a document or a whole family) presentation only: the
    /// game promises that what it holds never changes game state, so a
    /// pack that only patches it, or adds members to it, keeps vanilla
    /// saves like an art-only pack.
    #[must_use]
    pub fn presentation_only(mut self, doc: &str) -> Self {
        self.presentation.push(doc.to_owned());
        self
    }

    /// Keep a compact snapshot of each base file in an eager [`Placement::EachFile`]
    /// family. Every member is validated at load. For unpatched members,
    /// [`Content::value`](crate::Content::value) reconstructs the document on
    /// demand and [`Content::get`](crate::Content::get) retains the reconstructed
    /// tree for subsequent borrows. Neither operation reads the source again.
    ///
    /// [`Self::build`] rejects unknown documents, non-families and lazy families.
    #[must_use]
    pub fn compact(mut self, doc: &str) -> Self {
        self.compact.insert(doc.to_owned());
        self
    }

    /// Loads `doc` on first request instead of at mount.
    #[must_use]
    pub fn lazy(mut self, doc: &str) -> Self {
        if let Some(Ok(entry)) = self.docs.get_mut(doc) {
            entry.load = Load::Lazy;
        }
        self
    }

    /// Lets a root pack omit `doc`.
    #[must_use]
    pub fn optional(mut self, doc: &str) -> Self {
        if let Some(Ok(entry)) = self.docs.get_mut(doc) {
            entry.required = false;
        }
        self
    }

    /// Binds `codec` to `site`.
    #[must_use]
    pub fn codec(mut self, site: Site, codec: impl ShorthandCodec + 'static) -> Self {
        self.sites.push((site, Arc::new(codec)));
        self
    }

    /// Declares an overlay directory passed through untouched for the game.
    #[must_use]
    pub fn extra_dir(mut self, dir: &str) -> Self {
        self.extra_dirs
            .push(RelPath::parse(dir).map_err(|_| dir.to_owned()));
        self
    }

    /// Validates everything and returns the spec.
    ///
    /// # Errors
    ///
    /// The first inconsistency found.
    pub fn build(self) -> Result<ContentSpec, ContentSpecError> {
        let mut docs = BTreeMap::new();
        for (name, entry) in self.docs {
            docs.insert(name, entry.map_err(ContentSpecError::BadPath)?);
        }
        let families: BTreeSet<String> = docs
            .iter()
            .filter(|(_, e)| matches!(e.placement, Placement::EachFile { .. }))
            .map(|(n, _)| n.clone())
            .collect();
        validate_spec_with(&self.pack, &families).map_err(ContentSpecError::Spec)?;
        if let Some(name) = named_tables(&self.pack)
            .keys()
            .find(|t| families.contains(**t))
        {
            return Err(ContentSpecError::AmbiguousRefTarget((*name).to_owned()));
        }
        for name in self.open {
            match docs.get_mut(&name).map(|e| &mut e.placement) {
                Some(Placement::EachFile { open, .. }) => *open = true,
                _ => return Err(ContentSpecError::NotAFamily(name)),
            }
        }
        for name in self.presentation {
            match docs.get_mut(&name) {
                Some(entry) => entry.presentation = true,
                None => return Err(ContentSpecError::UnknownDoc(name)),
            }
        }
        for name in &self.compact {
            let Some(entry) = docs.get(name) else {
                return Err(ContentSpecError::UnknownDoc(name.clone()));
            };
            if !matches!(entry.placement, Placement::EachFile { .. }) {
                return Err(ContentSpecError::NotAFamily(name.clone()));
            }
            if entry.load != Load::Eager {
                return Err(ContentSpecError::CompactOnLazy(name.clone()));
            }
        }
        let extra_dirs = self
            .extra_dirs
            .into_iter()
            .collect::<Result<Vec<_>, _>>()
            .map_err(ContentSpecError::BadPath)?;
        check_placements(&self.pack, &docs, &extra_dirs)?;
        let codecs = self
            .sites
            .into_iter()
            .map(|(site, codec)| bind(&self.pack, &docs, &site, codec))
            .collect::<Result<Vec<_>, _>>()?;
        check_overlaps(&codecs)?;
        let eager = PackSpec {
            docs: self
                .pack
                .docs
                .iter()
                .filter(|(n, _)| {
                    docs.get(*n).is_some_and(|e| {
                        e.load == Load::Eager && !matches!(e.placement, Placement::EachFile { .. })
                    })
                })
                .map(|(n, d)| (n.clone(), d.clone()))
                .collect(),
            budgets: self.pack.budgets.clone(),
        };
        Ok(ContentSpec {
            pack: self.pack,
            docs,
            codecs,
            extra_dirs,
            eager,
            compact: self.compact,
        })
    }
}

fn dir_of(p: &Placement) -> (&RelPath, Option<&str>) {
    match p {
        Placement::File(f) => (f, None),
        Placement::MergedDir { dir, ext } | Placement::EachFile { dir, ext, .. } => {
            (dir, Some(ext))
        }
    }
}

fn check_placements(
    pack: &PackSpec,
    docs: &BTreeMap<String, DocEntry>,
    extra_dirs: &[RelPath],
) -> Result<(), ContentSpecError> {
    for name in pack.docs.keys().chain(docs.keys()) {
        if !(pack.docs.contains_key(name) && docs.contains_key(name)) {
            return Err(ContentSpecError::Unplaced(name.clone()));
        }
    }
    let named = named_tables(pack);
    for (name, entry) in docs {
        let layout = pack.docs[name].layout;
        let want = match entry.placement {
            Placement::MergedDir { .. } => Layout::Dir,
            Placement::File(_) | Placement::EachFile { .. } => Layout::File,
        };
        if layout != want {
            return Err(ContentSpecError::LayoutMismatch(name.clone()));
        }
        let (path, _) = dir_of(&entry.placement);
        let top = path.segments().next().unwrap_or_default();
        if top == PATCHES_DIR || top == ASSETS_DIR {
            return Err(ContentSpecError::ReservedDir(name.clone()));
        }
        let lazy =
            entry.load == Load::Lazy || matches!(entry.placement, Placement::EachFile { .. });
        if let Some((table, _)) = named.iter().find(|(_, loc)| loc.doc == name.as_str())
            && lazy
        {
            return Err(ContentSpecError::LazyNamedTable((*table).to_owned()));
        }
    }
    let mut paths: Vec<(String, &RelPath, Option<&str>)> = docs
        .iter()
        .map(|(n, e)| {
            let (p, ext) = dir_of(&e.placement);
            (n.clone(), p, ext)
        })
        .collect();
    paths.extend(
        extra_dirs
            .iter()
            .map(|d| (format!("extra:{d}"), d, Some(""))),
    );
    for (i, (a, pa, ea)) in paths.iter().enumerate() {
        for (b, pb, eb) in &paths[i + 1..] {
            if overlaps(pa, *ea, pb, *eb) {
                return Err(ContentSpecError::Overlap(a.clone(), b.clone()));
            }
        }
    }
    Ok(())
}

/// Whether two placements could claim the same file. An extra directory
/// (extension `""`) claims every file under it.
fn overlaps(a: &RelPath, ea: Option<&str>, b: &RelPath, eb: Option<&str>) -> bool {
    let under = |p: &RelPath, dir: &RelPath| p.strip_dir(dir.as_str()).is_some();
    let ext_ok = |file: &RelPath, ext: &str| ext.is_empty() || file.extension() == Some(ext);
    match (ea, eb) {
        (None, None) => a == b,
        (None, Some(e)) => under(a, b) && ext_ok(a, e),
        (Some(e), None) => under(b, a) && ext_ok(b, e),
        (Some(x), Some(y)) => {
            (x == y || x.is_empty() || y.is_empty()) && (a == b || under(a, b) || under(b, a))
        }
    }
}

fn bind(
    pack: &PackSpec,
    docs: &BTreeMap<String, DocEntry>,
    site: &Site,
    codec: Arc<dyn ShorthandCodec>,
) -> Result<Binding, ContentSpecError> {
    let bad = |s: &str| ContentSpecError::BadSite(s.to_owned());
    let (doc, path, row): (String, Option<Vec<SiteStep>>, &StructTy) = match site {
        Site::Rows(table) => {
            let named = named_tables(pack);
            let loc = named.get(table.as_str()).ok_or_else(|| bad(table))?;
            let Rows::Uniform(Ty::Struct(row)) = &loc.ty.rows else {
                return Err(bad(table));
            };
            let path = loc
                .fields
                .iter()
                .map(|f| SiteStep::Field((*f).to_owned()))
                .collect();
            (loc.doc.to_owned(), Some(path), row)
        }
        Site::Root(doc) => {
            let spec = pack.docs.get(doc).ok_or_else(|| bad(doc))?;
            let one_file = docs
                .get(doc)
                .is_some_and(|e| !matches!(e.placement, Placement::MergedDir { .. }));
            match &spec.root {
                Ty::Struct(st) if one_file => (doc.clone(), None, st),
                _ => return Err(bad(doc)),
            }
        }
        Site::NestedRows { doc, path } => {
            let at = || ContentSpecError::BadSite(format!("{doc}:{}", spell_path(path)));
            let spec = pack.docs.get(doc).ok_or_else(at)?;
            let row = nested_row(&spec.root, path).ok_or_else(at)?;
            (doc.clone(), Some(path.clone()), row)
        }
    };
    if let Some(k) = codec.keys().iter().find(|k| row.fields.contains_key(**k)) {
        return Err(ContentSpecError::CodecKeyIsField(k));
    }
    if let Some(w) = codec
        .writes()
        .iter()
        .find(|w| !row.fields.contains_key(**w))
    {
        return Err(ContentSpecError::CodecWritesUnknown(w));
    }
    Ok(Binding { doc, path, codec })
}

/// The row struct of the table `path` leads to from `root`: each step a
/// field of a struct or the rows of a uniform table (unwrapping nullable
/// fields, tables, and rows), ending at a table of struct rows.
fn nested_row<'a>(root: &'a Ty, path: &[SiteStep]) -> Option<&'a StructTy> {
    let mut ty = root;
    for step in path {
        ty = match (step, ty.unwrap_nullable()) {
            (SiteStep::Field(f), Ty::Struct(st)) => &st.fields.get(f)?.ty,
            (SiteStep::Row, Ty::Table(t)) => match &t.rows {
                Rows::Uniform(row) => row,
                Rows::BySlot(_) => return None,
            },
            _ => return None,
        };
    }
    match ty.unwrap_nullable() {
        Ty::Table(t) => match &t.rows {
            Rows::Uniform(row) => match row.unwrap_nullable() {
                Ty::Struct(st) => Some(st),
                _ => None,
            },
            _ => None,
        },
        _ => None,
    }
}

/// A site path as diagnostics spell it: fields by name, rows as `*`.
fn spell_path(path: &[SiteStep]) -> String {
    let steps: Vec<&str> = path
        .iter()
        .map(|s| match s {
            SiteStep::Field(f) => f.as_str(),
            SiteStep::Row => "*",
        })
        .collect();
    steps.join("/")
}

/// Refuses two codecs bound to the same records that share a key.
fn check_overlaps(codecs: &[Binding]) -> Result<(), ContentSpecError> {
    for (i, a) in codecs.iter().enumerate() {
        let records = a.record_path();
        for b in &codecs[i + 1..] {
            if a.doc != b.doc || b.record_path() != records {
                continue;
            }
            if let Some(k) = a.codec.keys().iter().find(|k| b.codec.keys().contains(k)) {
                return Err(ContentSpecError::OverlappingCodecKeys(k));
            }
        }
    }
    Ok(())
}
