//! Where a game's documents live in a pack, and how they load.
//!
//! A [`ContentSpec`] wraps the type model ([`PackSpec`]) with one
//! [`Placement`] per document, a [`Load`] mode, shorthand codec bindings
//! and the extra overlay directories the game reads itself. It is built
//! through [`ContentSpecBuilder::build`], which rejects every inconsistency
//! before any pack loads, so the loader never meets a half-valid spec.

use crate::codec::ShorthandCodec;
use crate::source::RelPath;
use crate::ty::{Layout, PackSpec, SpecError, StructTy, Ty, named_tables, validate_spec_with};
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
    /// Struct fields from the document root to the table (`Rows` only).
    pub(crate) fields: Option<Vec<String>>,
    /// The codec.
    pub(crate) codec: Arc<dyn ShorthandCodec>,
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
    /// A codec site names no table or document, or a root that is not a
    /// one-file struct.
    BadSite(String),
    /// A codec key is also a record field.
    CodecKeyIsField(&'static str),
    /// A codec writes a field the record does not declare.
    CodecWritesUnknown(&'static str),
    /// Only a family ([`Placement::EachFile`]) can be opened to new members.
    NotAFamily(String),
    /// A builder call names no placed document.
    UnknownDoc(String),
    /// A family shares its name with a named table, so a reference to the
    /// name could mean either.
    AmbiguousRefTarget(String),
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
}

impl fmt::Debug for ContentSpec {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ContentSpec")
            .field("docs", &self.docs)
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

    pub(crate) fn bindings(&self, spec_doc: &str) -> impl Iterator<Item = &Binding> {
        self.codecs.iter().filter(move |b| b.doc == spec_doc)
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
    let (doc, fields, row): (String, Option<Vec<String>>, &StructTy) = match site {
        Site::Rows(table) => {
            let named = named_tables(pack);
            let loc = named.get(table.as_str()).ok_or_else(|| bad(table))?;
            let crate::ty::Rows::Uniform(Ty::Struct(row)) = &loc.ty.rows else {
                return Err(bad(table));
            };
            let fields = loc.fields.iter().map(|f| (*f).to_owned()).collect();
            (loc.doc.to_owned(), Some(fields), row)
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
    Ok(Binding { doc, fields, codec })
}
