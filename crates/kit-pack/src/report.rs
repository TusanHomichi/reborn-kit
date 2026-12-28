//! Typed, located loader errors. Callers match [`KitPackErrorKind`]
//! variants and read [`Location`] pointers and spans; nothing downstream
//! parses messages.

use crate::constraints::Violation;
use crate::error::{PatchError, PatchErrorKind, Seg};
use crate::loader::{AssetConflict, SemanticConflict, SemanticDuplicate};
use crate::manifest::{PackId, PackIdError, PackKind, RelationKind, RelationProblem};
use crate::provenance::ConflictKind;
use crate::source::{FileError, RelPath, SourceError};
use kit_diag::{
    DecodeError, DecodeErrorKind, FileId, JsonPointer, Location, SourceMap, SyntaxErrorKind,
};
use std::fmt::{self, Write as _};
use std::ops::RangeInclusive;
use std::sync::Arc;

/// Every failure the pack layer reports.
#[derive(Debug, Clone)]
#[non_exhaustive]
pub enum KitPackErrorKind {
    /// A source could not list or read a file.
    Source(SourceError),
    /// A file is not valid JSON (a repeated member included).
    Syntax(SyntaxErrorKind),
    /// A manifest value does not decode as its declared type.
    Decode(DecodeErrorKind),
    /// A pack folder has no `mod.json`.
    MissingManifest,
    /// A pack uses an older descriptor name; rename it to `mod.json`.
    LegacyManifest {
        /// The legacy file found.
        found: &'static str,
    },
    /// `mod.json` is not a JSON object.
    ManifestNotObject,
    /// `schema_version` outside what this build reads.
    UnsupportedSchemaVersion {
        /// Declared version (`None` when not a non-negative integer).
        found: Option<u64>,
        /// Versions this build reads.
        supported: RangeInclusive<u32>,
    },
    /// A pack id (the pack's own or one a relation names) is invalid.
    InvalidPackId {
        /// The text found.
        raw: String,
        /// What is wrong with it.
        problem: PackIdError,
    },
    /// A version or version requirement is not valid semver.
    InvalidVersion {
        /// The text found.
        raw: String,
        /// The semver parser's explanation.
        reason: String,
    },
    /// `game` is not an object.
    GameBlockNotObject,
    /// The `game` block names another game.
    WrongGame {
        /// This game's namespace.
        expected: &'static str,
        /// The namespace found.
        found: String,
    },
    /// An invalid manifest relation.
    Relation {
        /// Which relation.
        relation: RelationKind,
        /// The id it names.
        target: PackId,
        /// What is wrong with it.
        problem: RelationProblem,
    },
    /// The packs given to the loader are not one root followed by overlays.
    BadLoadOrder {
        /// Position in the load order.
        index: usize,
        /// Kind found there.
        kind: PackKind,
    },
    /// A pack needs a capability the host does not provide.
    MissingHostCapability {
        /// The capability.
        capability: String,
    },
    /// A `patches/` file that no document owns.
    UnknownPatchTarget {
        /// Pack-relative path below `patches/`.
        path: RelPath,
    },
    /// An asset path that is a document file (documents change only via
    /// patches).
    DocumentAsAsset {
        /// Pack-relative path below `assets/`.
        path: RelPath,
        /// Document owning the path.
        doc: String,
    },
    /// A file a pack of this kind may not contain.
    UnexpectedFile {
        /// Pack-relative path.
        path: RelPath,
        /// Kind of the pack.
        kind: PackKind,
    },
    /// A root pack lacks a required document.
    MissingRequiredDoc {
        /// Document name.
        doc: String,
    },
    /// A document the content spec does not declare (or not yet mounted).
    UnknownDoc {
        /// The name asked for.
        doc: String,
    },
    /// The patch engine rejected a document or patch (shape, apply or diff).
    Patch(PatchErrorKind),
    /// A shorthand and a plain member edit the same stored field.
    ShorthandConflict {
        /// The codec.
        codec: &'static str,
        /// The stored field both edit.
        field: String,
    },
    /// A codec expanded into a field it does not declare in `writes()`.
    ShorthandOutsideWrites {
        /// The codec.
        codec: &'static str,
        /// The undeclared field.
        field: String,
    },
    /// A shorthand in a complete value (`$replace`, an enclosing table's
    /// `$add`, a mod-added document), or in a row added to the bound table
    /// by a codec that offers no
    /// [`expand_new`](crate::codec::ShorthandCodec::expand_new): there is no
    /// base record to expand against.
    ShorthandWithoutBase {
        /// The codec.
        codec: &'static str,
    },
    /// A file that patches a member of an open family another pack added,
    /// from a pack that does not order itself after that one: it is read
    /// as a whole new member instead, and failed as one (`cause`).
    UnorderedMemberPatch {
        /// The pack that adds the member first.
        added_by: PackId,
        /// Why the file failed as a whole member.
        cause: Box<KitPackErrorKind>,
    },
    /// A consumer shorthand codec rejected its input (typed error inside;
    /// downcast to the consumer's error type).
    Shorthand(Arc<dyn std::error::Error + Send + Sync>),
    /// A conflict the host's policy refuses.
    Conflict {
        /// Classification.
        kind: ConflictKind,
        /// The earlier writer (`None` for base data).
        earlier: Option<PackId>,
        /// The later writer.
        later: PackId,
    },
    /// Two overlays supply one asset in a way the host's policy refuses
    /// (by default: neither is ordered after the other and the bytes
    /// differ, so which one wins depends on load order alone).
    AssetConflict(AssetConflict),
    /// Two overlays claim the same semantic resource (such as an event ID,
    /// script handler, logical audio cue, or formula slot) in a way the
    /// host's policy refuses.
    SemanticConflict(Box<SemanticConflict>),
    /// One pack claims the same semantic resource in more than one place.
    SemanticDuplicate(Box<SemanticDuplicate>),
    /// A semantic claim referenced a load-order layer index outside this
    /// mounted stack.
    InvalidSemanticLayer {
        /// Semantic resource identifier.
        resource: String,
        /// Out-of-range layer index supplied by the caller.
        layer: usize,
        /// Number of mounted layers in the stack.
        layer_count: usize,
    },
    /// A post-merge rule failed (dangling reference or exceeded budget).
    Constraint(Violation),
    /// A pack holds content derived from the original release and may not
    /// be exported without the explicit derived-content opt-in.
    DerivedContent {
        /// Pack-relative path of the derived file.
        path: RelPath,
    },
}

/// A pack-layer error with its location and, when known, the pack
/// responsible. The kind is boxed so `Result<T, KitPackError>` stays small.
#[derive(Debug, Clone)]
pub struct KitPackError {
    /// What went wrong.
    pub kind: Box<KitPackErrorKind>,
    /// Where, when the error has a structural location.
    pub at: Option<Location>,
    /// Pack responsible, when known.
    pub pack: Option<PackId>,
}

impl KitPackError {
    /// An error at `at`.
    #[must_use]
    pub fn new(kind: KitPackErrorKind, at: Option<Location>) -> Self {
        Self {
            kind: Box::new(kind),
            at,
            pack: None,
        }
    }

    /// The same error attributed to `pack` (an earlier attribution wins).
    #[must_use]
    pub fn in_pack(mut self, pack: &PackId) -> Self {
        self.pack.get_or_insert_with(|| pack.clone());
        self
    }

    /// Wraps a decode error whose origin is in `file`.
    #[must_use]
    pub fn decode(file: FileId, error: DecodeError) -> Self {
        let file = if error.origin.file.is_synthetic() {
            file
        } else {
            error.origin.file
        };
        Self::new(
            KitPackErrorKind::Decode(error.kind),
            Some(Location {
                file,
                span: error.origin.span,
                pointer: error.pointer,
            }),
        )
    }

    /// Wraps a read or syntax failure.
    #[must_use]
    pub fn file(error: FileError) -> Self {
        match error {
            FileError::Source(e) => Self::new(KitPackErrorKind::Source(e), None),
            FileError::Syntax(file, e) => Self::new(
                KitPackErrorKind::Syntax(e.kind),
                Some(Location {
                    file,
                    span: e.span,
                    pointer: JsonPointer::root(),
                }),
            ),
        }
    }

    /// Wraps an engine error found in `file`, resolving its structured path
    /// to a pointer and token span in that file's text. The text is
    /// tokenized again only here, on the cold error path.
    #[must_use]
    pub fn patch(sources: &SourceMap, file: FileId, error: &PatchError) -> Self {
        let pointer = pointer_of(&error.path);
        Self::new(
            KitPackErrorKind::Patch(error.kind.clone()),
            Some(locate(sources, file, pointer)),
        )
    }

    /// The pointer of the location, as text (empty when unlocated).
    #[must_use]
    pub fn pointer(&self) -> String {
        self.at
            .as_ref()
            .map_or_else(String::new, |at| at.pointer.to_string())
    }
}

impl From<KitPackErrorKind> for KitPackError {
    fn from(kind: KitPackErrorKind) -> Self {
        Self::new(kind, None)
    }
}

/// The JSON pointer a structured engine path names inside one file: fields
/// and directives by name, keys by their member name, array positions by
/// index. Documents and files only select the file; grid cells, set
/// elements and the keys a `$delete` list holds are not members, so the
/// pointer stops at their container (the loader spells a `$delete` key as
/// its element, reading the file with the table's key grammar).
#[must_use]
pub fn pointer_of(path: &[Seg]) -> JsonPointer {
    let mut pointer = JsonPointer::root();
    let mut deleting = false;
    for seg in path {
        pointer = match seg {
            Seg::Doc(_) | Seg::File(_) => continue,
            Seg::Key(_) if deleting => break,
            Seg::Field(f) => pointer.child(f.clone()),
            Seg::Key(k) => pointer.child(k.name()),
            Seg::Index(i) => pointer.child(i.to_string()),
            Seg::Directive(d) => pointer.child(*d),
            Seg::Cell(..) | Seg::Elem(_) => break,
        };
        deleting = *seg == Seg::Directive("$delete");
    }
    pointer
}

/// Resolves `pointer` against the retained text of `file`, landing on the
/// deepest token the file spells out.
#[must_use]
pub fn locate(sources: &SourceMap, file: FileId, pointer: JsonPointer) -> Location {
    let parsed = sources
        .file(file)
        .and_then(|f| kit_diag::parse(file, &f.text).ok());
    match parsed {
        Some(root) => Location::resolve(file, &root, pointer),
        None => Location {
            file,
            span: kit_diag::Span::default(),
            pointer,
        },
    }
}

impl fmt::Display for KitPackErrorKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Source(e) => write!(f, "{e}"),
            Self::Syntax(k) => write!(f, "invalid JSON: {k:?}"),
            Self::Decode(k) => write!(f, "{k}"),
            Self::MissingManifest => f.write_str("folder has no mod.json"),
            Self::LegacyManifest { found } => write!(
                f,
                "found legacy `{found}`; rename it to `mod.json` and update its fields"
            ),
            Self::ManifestNotObject => f.write_str("mod.json must be an object"),
            Self::UnsupportedSchemaVersion { found, supported } => write!(
                f,
                "schema_version {found:?} is not supported (this build reads {}..={})",
                supported.start(),
                supported.end()
            ),
            Self::InvalidPackId { raw, problem } => write!(f, "`{raw}`: {problem}"),
            Self::InvalidVersion { raw, reason } => write!(f, "`{raw}` is not semver: {reason}"),
            Self::GameBlockNotObject => f.write_str("`game` must be an object"),
            Self::WrongGame { expected, found } => {
                write!(f, "this pack is for `{found}`, not `{expected}`")
            }
            Self::Relation {
                relation,
                target,
                problem,
            } => write!(f, "{relation:?} `{target}`: {problem:?}"),
            Self::BadLoadOrder { index, kind } => {
                write!(f, "load order position {index} holds a {kind:?} pack")
            }
            Self::MissingHostCapability { capability } => {
                write!(f, "needs host capability `{capability}`")
            }
            Self::UnknownPatchTarget { path } => write!(f, "no document owns `patches/{path}`"),
            Self::DocumentAsAsset { path, doc } => {
                write!(
                    f,
                    "`assets/{path}` is document `{doc}`; change it with a patch"
                )
            }
            Self::UnexpectedFile { path, kind } => {
                write!(f, "`{path}` does not belong in a {kind:?} pack")
            }
            Self::MissingRequiredDoc { doc } => write!(f, "root pack lacks document `{doc}`"),
            Self::UnknownDoc { doc } => write!(f, "no document `{doc}`"),
            Self::Patch(k) => write!(f, "{k:?}"),
            Self::ShorthandConflict { codec, field } => write!(
                f,
                "shorthand `{codec}` and a plain edit both write `{field}`"
            ),
            Self::ShorthandOutsideWrites { codec, field } => {
                write!(f, "shorthand `{codec}` wrote undeclared field `{field}`")
            }
            Self::ShorthandWithoutBase { codec } => write!(
                f,
                "shorthand `{codec}` needs an existing record; write complete values in full"
            ),
            Self::UnorderedMemberPatch { added_by, cause } => write!(
                f,
                "`{added_by}` adds this member and this pack does not load after it, so the \
                 file is read as a whole new member ({cause}); declare `requires` or \
                 `load_after` on `{added_by}` to patch it"
            ),
            Self::Shorthand(e) => write!(f, "{e}"),
            Self::Conflict {
                kind,
                earlier,
                later,
            } => match earlier {
                Some(e) => write!(f, "{kind:?} between `{e}` and `{later}`"),
                None => write!(f, "{kind:?} by `{later}`"),
            },
            Self::AssetConflict(c) => match c.kind {
                ConflictKind::UnorderedFieldConflict => write!(
                    f,
                    "`{}` and `{}` both supply asset `{}` and neither loads after the other; \
                     declare `load_after` on the one that should win",
                    c.earlier, c.later, c.path
                ),
                kind => write!(
                    f,
                    "{kind:?} between `{}` and `{}` at asset `{}`",
                    c.earlier, c.later, c.path
                ),
            },
            Self::SemanticConflict(c) => match c.kind {
                ConflictKind::UnorderedFieldConflict => write!(
                    f,
                    "`{}` ({}) and `{}` ({}) both define `{}` and neither loads after the other; \
                     declare `load_after` on the one that should win",
                    c.earlier, c.earlier_source, c.later, c.later_source, c.resource
                ),
                kind => write!(
                    f,
                    "{kind:?} between `{}` ({}) and `{}` ({}) at `{}`",
                    c.earlier, c.earlier_source, c.later, c.later_source, c.resource
                ),
            },
            Self::SemanticDuplicate(d) => write!(
                f,
                "duplicate `{}` in `{}` (`{}` and `{}`)",
                d.resource, d.pack, d.earlier_source, d.later_source
            ),
            Self::InvalidSemanticLayer {
                resource,
                layer,
                layer_count,
            } => write!(
                f,
                "semantic resource `{resource}` references layer {layer}, but stack has {layer_count} layers"
            ),
            Self::Constraint(v) => write!(f, "{v}"),
            Self::DerivedContent { path } => write!(
                f,
                "`{path}` is derived from the original release; export needs the derived-content opt-in"
            ),
        }
    }
}

impl fmt::Display for KitPackError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if let Some(pack) = &self.pack {
            write!(f, "[{pack}] ")?;
        }
        write!(f, "{}", self.kind)?;
        if let Some(at) = &self.at
            && !at.pointer.is_root()
        {
            write!(f, " at `{}`", at.pointer)?;
        }
        Ok(())
    }
}

impl std::error::Error for KitPackError {}

/// Every error one load or check found (never just the first).
#[derive(Debug, Clone, Default)]
pub struct Report {
    /// Errors in discovery order.
    pub errors: Vec<KitPackError>,
}

impl Report {
    /// Whether no errors were found.
    #[must_use]
    pub fn is_ok(&self) -> bool {
        self.errors.is_empty()
    }

    /// Compiler-style rendering with file, line and column for each error.
    #[must_use]
    pub fn render(&self, sources: &SourceMap) -> String {
        let mut out = String::new();
        for error in &self.errors {
            let _ = write!(out, "error: {error}");
            if let Some(at) = &error.at
                && let Some(file) = sources.file(at.file)
            {
                let (line, col) = kit_diag::line_col(&file.text, at.span.start);
                let _ = write!(
                    out,
                    "\n  --> {}/{}:{line}:{col}",
                    file.source_label, file.path
                );
            }
            out.push('\n');
        }
        out
    }
}

impl fmt::Display for Report {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        for e in &self.errors {
            writeln!(f, "{e}")?;
        }
        Ok(())
    }
}

impl std::error::Error for Report {}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::key::{Atom, Key};

    #[test]
    fn structured_paths_map_to_file_pointers() {
        let path = [
            Seg::Doc("items".into()),
            Seg::File("a.json".into()),
            Seg::Directive("$add"),
            Seg::Key(Key::int(7)),
            Seg::Field("stats".into()),
            Seg::Index(2),
            Seg::Cell(1, 1),
            Seg::Field("unreached".into()),
        ];
        assert_eq!(pointer_of(&path).to_string(), "/$add/7/stats/2");
        assert_eq!(
            pointer_of(&[Seg::Field("tags".into()), Seg::Elem(Atom::Int(3))]).to_string(),
            "/tags"
        );
        // A deleted key is an element of `$delete`, not a member named by it.
        let deleted = [Seg::Directive("$delete"), Seg::Key(Key::int(7))];
        assert_eq!(pointer_of(&deleted).to_string(), "/$delete");
    }

    #[test]
    fn errors_stay_small() {
        assert!(std::mem::size_of::<KitPackError>() <= 96);
    }
}
