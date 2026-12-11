//! Typed failures. Every error names a structured path and a kind; nothing in
//! the engine or its tests matches on message text.

use crate::key::{Atom, Key};
use std::fmt;

/// One step of a structured path.
///
/// Paths are never joined into dotted strings: string keys may contain dots,
/// so only a sequence of typed steps identifies a location unambiguously.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Seg {
    /// A pack document (one file, or one merged directory).
    Doc(String),
    /// One file of a merged directory.
    File(String),
    /// A struct or union field.
    Field(String),
    /// A table record.
    Key(Key),
    /// A position in a wire array (decode errors only).
    Index(usize),
    /// A grid cell `(row, col)`.
    Cell(u32, u32),
    /// A primitive set element.
    Elem(Atom),
    /// A patch directive such as `$add`.
    Directive(&'static str),
}

/// A borrowed path step, pushed while applying a patch so the hot path never
/// allocates. Converted to [`Seg`] only when something is recorded.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SegRef<'a> {
    /// See [`Seg::Doc`].
    Doc(&'a str),
    /// See [`Seg::Field`].
    Field(&'a str),
    /// See [`Seg::Key`].
    Key(&'a Key),
    /// See [`Seg::Cell`].
    Cell(u32, u32),
    /// See [`Seg::Elem`].
    Elem(&'a Atom),
}

impl SegRef<'_> {
    /// The owned step.
    #[must_use]
    pub fn to_owned_seg(self) -> Seg {
        match self {
            Self::Doc(d) => Seg::Doc(d.to_owned()),
            Self::Field(f) => Seg::Field(f.to_owned()),
            Self::Key(k) => Seg::Key(k.clone()),
            Self::Cell(r, c) => Seg::Cell(r, c),
            Self::Elem(a) => Seg::Elem(a.clone()),
        }
    }
}

/// Converts a borrowed path into an owned one.
#[must_use]
pub fn owned_path(path: &[SegRef<'_>]) -> Vec<Seg> {
    path.iter().map(|s| s.to_owned_seg()).collect()
}

/// JSON type a position expected.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Expected {
    /// `true` or `false`.
    Bool,
    /// An integer.
    Integer,
    /// Any number.
    Number,
    /// A string.
    String,
    /// An array.
    Array,
    /// An object.
    Object,
}

/// Why a decode, parse, apply, or diff step failed.
///
/// New kinds may come in a minor release, so a match outside this crate
/// needs a wildcard arm; one naming every kind does not compile:
#[doc = concat!("```compile_fail,E0004\n", include_str!("non_exhaustive/patch_error_kind.rs"), "```")]
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum PatchErrorKind {
    // Shape errors: a Draft 2020-12 patch schema rejects these too.
    /// Input bytes are not JSON.
    NotJson {
        /// 1-based line of the syntax error.
        line: usize,
        /// 1-based column of the syntax error.
        column: usize,
    },
    /// One object spells a member name twice. Plain JSON readers keep the
    /// last one; the kit's parser refuses, so a patch can never name one
    /// record or field twice and have the first silently vanish.
    DuplicateMember(String),
    /// Wrong JSON type.
    WrongType(Expected),
    /// A number with a fractional part where an integer belongs.
    NotAnInteger,
    /// A number outside the declared range.
    OutOfRange,
    /// An integer that is not one of a closed ladder's steps.
    NotOnLadder {
        /// The rejected value.
        value: i64,
        /// Nearest step below, if any.
        below: Option<i64>,
        /// Nearest step above, if any.
        above: Option<i64>,
    },
    /// A string outside a closed enum.
    UnknownEnum,
    /// A string longer than its declared character limit.
    TooLong,
    /// A string holding this character, which its declared set lacks.
    OutsideCharset(char),
    /// A list longer than its declared limit.
    TooManyItems,
    /// A field the type does not declare.
    UnknownField(String),
    /// A `$`-prefixed key in data (reserved for directives).
    ReservedKey(String),
    /// A `$` directive this position does not accept.
    UnknownDirective(String),
    /// `$replace` must be the only key of its object.
    ReplaceNotAlone,
    /// A directive whose value has the wrong form.
    BadDirectiveValue(&'static str),
    /// A directive with nothing in it.
    EmptyDirective(&'static str),
    /// A write to a code-encoded, read-only field.
    ReadOnlyField(String),
    /// A write to a field that needs a capability the mod or host lacks.
    MissingCapability {
        /// The field.
        field: String,
        /// The capability it needs.
        capability: String,
    },
    /// `$unset` on a required field.
    UnsetRequired(String),
    /// A complete value without a required field.
    MissingField(String),
    /// A union tag naming no variant.
    UnknownVariant(String),
    /// A sparse union patch whose fields fit no single variant.
    FieldsSpanVariants,
    /// A key that does not parse under the table's key grammar.
    InvalidKey(String),
    /// A slot key outside every slot class.
    NoSuchSlot,
    /// `$add` on a table that does not allow additions.
    AddNotAllowed,
    /// `$delete` on a table that does not allow deletions.
    DeleteNotAllowed,
    /// A repeated element in a set, `$add`/`$remove`, or `$delete`.
    DuplicateElement,

    // Shape errors JSON Schema cannot express (documented gaps).
    /// An integral float (`1.0`, `1e2`) where an integer-strict table wants an integer.
    IntegralFloat,
    /// One element both added and removed by one set patch.
    AddRemoveOverlap,
    /// One grid cell written twice by one patch.
    DuplicateCell,
    /// One record both edited and deleted by one patch.
    EditAndDelete,
    /// One record both edited and added by one patch.
    EditAndAdd,
    /// One record both added and deleted by one patch.
    AddAndDelete,

    // Base-dependent errors raised while applying.
    /// An edit to a key that never existed.
    UnknownKey,
    /// A delete of a key that never existed in base or any earlier mod.
    UnknownDeleteKey,
    /// An edit of a record an earlier mod deleted.
    EditOfDeletedRecord {
        /// Load-order index of the deleting mod.
        deleted_by: u32,
    },
    /// An add of a key that already exists.
    AddExisting {
        /// Load-order index of the mod that added it, or `None` for base.
        added_by: Option<u32>,
    },
    /// A dense table must lose records only from its tail.
    DenseTail,
    /// A dense table's new keys must continue its positions without gaps.
    DenseGap,
    /// A sparse union patch naming a field the current variant lacks.
    FieldNotInVariant(String),
    /// A sparse patch on a value that is absent or null.
    SparseOnAbsent,
    /// A grid cell outside the grid.
    CellOutOfBounds,
    /// `$remove` of an element that was never in the set.
    UnknownSetElement,

    // Uniqueness rules (static gaps, also raised on base data).
    /// Two records with one key.
    DuplicateKey,
    /// Two files of a merged directory defining one key.
    DuplicateKeyAcrossFiles(String),
    /// A dense table whose key field disagrees with the record position.
    DenseKeyMismatch,

    // Diff-only errors.
    /// An edit to a field a patch may not write.
    UnwritableChanged(String),
    /// A merged-directory record that moved to another file.
    HomeMoved,
    /// A change the table's add/delete permissions forbid.
    ForbiddenResize,
}

impl PatchErrorKind {
    /// The kind for a syntax error of the kit's JSON parser on `text`.
    #[must_use]
    pub fn from_syntax(text: &str, e: &kit_diag::SyntaxError) -> Self {
        match &e.kind {
            kit_diag::SyntaxErrorKind::DuplicateKey { key, .. } => {
                Self::DuplicateMember(key.clone())
            }
            _ => {
                let (line, column) = kit_diag::line_col(text, e.span.start);
                Self::NotJson { line, column }
            }
        }
    }
}

/// Broad class of an [`PatchErrorKind`], used by the schema-equivalence tests.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ErrorClass {
    /// The generated JSON Schema rejects the same input.
    Shape,
    /// Static, but outside what Draft 2020-12 can express.
    ShapeGap,
    /// Depends on the base the patch applies to.
    Apply,
    /// A diff cannot be expressed as a patch.
    Diff,
}

impl PatchErrorKind {
    /// The class of this kind.
    #[must_use]
    pub fn class(&self) -> ErrorClass {
        use PatchErrorKind as K;
        match self {
            K::IntegralFloat
            | K::DuplicateMember(_)
            | K::DuplicateKey
            | K::DuplicateKeyAcrossFiles(_)
            | K::DenseKeyMismatch
            | K::AddRemoveOverlap
            | K::DuplicateCell
            | K::EditAndDelete
            | K::EditAndAdd
            | K::AddAndDelete => ErrorClass::ShapeGap,
            K::UnknownKey
            | K::UnknownDeleteKey
            | K::EditOfDeletedRecord { .. }
            | K::AddExisting { .. }
            | K::DenseTail
            | K::DenseGap
            | K::FieldNotInVariant(_)
            | K::SparseOnAbsent
            | K::CellOutOfBounds
            | K::UnknownSetElement
            | K::ForbiddenResize => ErrorClass::Apply,
            K::UnwritableChanged(_) | K::HomeMoved => ErrorClass::Diff,
            _ => ErrorClass::Shape,
        }
    }
}

/// A failure at a structured path.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PatchError {
    /// Where, outermost step first.
    pub path: Vec<Seg>,
    /// What went wrong.
    pub kind: PatchErrorKind,
}

impl PatchError {
    /// An error at the current position.
    #[must_use]
    pub fn new(kind: PatchErrorKind) -> Self {
        Self {
            path: Vec::new(),
            kind,
        }
    }

    /// Prefixes one enclosing step while the error unwinds, so successful
    /// traversals never build paths.
    #[must_use]
    pub fn at(mut self, seg: Seg) -> Self {
        self.path.insert(0, seg);
        self
    }
}

impl From<PatchErrorKind> for PatchError {
    fn from(kind: PatchErrorKind) -> Self {
        Self::new(kind)
    }
}

impl fmt::Display for Seg {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Doc(d) => write!(f, "<{d}>"),
            Self::File(x) => write!(f, "<file {x}>"),
            Self::Field(x) => write!(f, ".{x}"),
            Self::Key(k) => write!(f, "[{k}]"),
            Self::Index(i) => write!(f, "[#{i}]"),
            Self::Cell(r, c) => write!(f, "[{r},{c}]"),
            Self::Elem(a) => write!(f, "{{{a}}}"),
            Self::Directive(d) => write!(f, ".{d}"),
        }
    }
}

impl fmt::Display for PatchError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        for seg in &self.path {
            write!(f, "{seg}")?;
        }
        write!(f, ": {:?}", self.kind)
    }
}

impl std::error::Error for PatchError {}

/// Shorthand for engine results.
pub type Result<T, E = PatchError> = std::result::Result<T, E>;
