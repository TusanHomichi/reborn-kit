//! The type model a game declares for its pack: one table abstraction with
//! three wire encodings, tagged unions, sets, grids, ladders, references,
//! read-only and capability-gated fields, and post-merge constraints.

use crate::key::{Key, KeyTy};
use crate::num::FloatPolicy;
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};

/// A value type.
#[derive(Debug, Clone, PartialEq)]
pub enum Ty {
    /// `true`/`false`.
    Bool,
    /// Integer in `min..=max` (both within `±SAFE_INT`).
    Int {
        /// Smallest value.
        min: i64,
        /// Largest value.
        max: i64,
    },
    /// Float in `min..=max`, canonicalized by the document's number policy.
    Float {
        /// Smallest value.
        min: f64,
        /// Largest value.
        max: f64,
    },
    /// String of at most `max_chars` Unicode scalar values, each in
    /// `charset` when one is given.
    Str {
        /// Character limit.
        max_chars: u32,
        /// The characters allowed; `None` allows any.
        charset: Option<Charset>,
    },
    /// One of a closed set of strings.
    Enum(Vec<String>),
    /// One of a closed, ascending scale of integers (a rating ladder).
    Ladder(Vec<i64>),
    /// A typed reference to a record of the named table, checked after merge.
    Ref {
        /// Target table name.
        table: String,
        /// Target table key grammar.
        key: KeyTy,
    },
    /// The inner type or JSON `null`.
    Nullable(Box<Ty>),
    /// Fixed fields.
    Struct(StructTy),
    /// Internally tagged union.
    Union(UnionTy),
    /// Ordered list, replaced whole.
    List {
        /// Item type.
        item: Box<Ty>,
        /// Length limit.
        max_items: u32,
    },
    /// Primitive set, patched with `$add`/`$remove`, stored sorted.
    Set(Box<Ty>),
    /// 2D grid of primitive cells, patched cell by cell.
    Grid {
        /// Cell type.
        cell: Box<Ty>,
        /// Limit on rows and on columns.
        max_dim: u32,
    },
    /// Keyed records.
    Table(Box<TableSpec>),
    /// Opaque JSON, replaced whole (used for inferred schemas).
    Any,
}

impl Ty {
    /// The inner type if nullable, else `self`.
    pub(crate) fn unwrap_nullable(&self) -> &Self {
        match self {
            Self::Nullable(inner) => inner,
            other => other,
        }
    }
}

/// Who may write a field.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Access {
    /// Any patch.
    Write,
    /// No patch: the value is code-encoded or derived, and the builder cannot
    /// write it back.
    ReadOnly,
    /// Only a mod that declares this capability, on a host that provides it.
    Capability(String),
}

/// One struct field.
#[derive(Debug, Clone, PartialEq)]
pub struct FieldDef {
    /// Field type.
    pub ty: Ty,
    /// Whether complete values must carry it.
    pub required: bool,
    /// Who may write it.
    pub access: Access,
    /// Wire value a complete value written by a patch (`$add` rows,
    /// `$replace` payloads, union switches) gets when it omits the field.
    /// Base data always spells every required field out.
    pub default: Option<Value>,
}

impl FieldDef {
    /// A required, writable field.
    #[must_use]
    pub fn req(ty: Ty) -> Self {
        Self {
            ty,
            required: true,
            access: Access::Write,
            default: None,
        }
    }

    /// An optional, writable field.
    #[must_use]
    pub fn opt(ty: Ty) -> Self {
        Self {
            required: false,
            ..Self::req(ty)
        }
    }

    /// The same field, read-only.
    #[must_use]
    pub fn read_only(mut self) -> Self {
        self.access = Access::ReadOnly;
        self
    }

    /// The same field with a declared default for complete values written
    /// by patches. [`validate_spec`] checks that it decodes as the field.
    #[must_use]
    pub fn with_default(mut self, value: Value) -> Self {
        self.default = Some(value);
        self
    }

    /// The same field, gated by a capability.
    #[must_use]
    pub fn gated(mut self, cap: &str) -> Self {
        self.access = Access::Capability(cap.to_owned());
        self
    }

    /// Whether a patch holding `caps` may write this field.
    #[must_use]
    pub fn writable(&self, caps: &BTreeSet<String>) -> bool {
        match &self.access {
            Access::Write => true,
            Access::ReadOnly => false,
            Access::Capability(c) => caps.contains(c),
        }
    }
}

/// Fixed fields by name.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct StructTy {
    /// The fields.
    pub fields: BTreeMap<String, FieldDef>,
}

impl StructTy {
    /// Builds a struct from `(name, field)` pairs.
    #[must_use]
    pub fn of(fields: Vec<(&str, FieldDef)>) -> Self {
        Self {
            fields: fields.into_iter().map(|(n, f)| (n.to_owned(), f)).collect(),
        }
    }
}

/// Internally tagged union: the `kind_field` names the variant, and a
/// variant's fields never survive a switch to another variant (naming the
/// kind in a patch replaces the whole value).
#[derive(Debug, Clone, PartialEq)]
pub struct UnionTy {
    /// Name of the field holding the variant name.
    pub kind_field: String,
    /// Variants by tag value.
    pub variants: BTreeMap<String, StructTy>,
}

impl UnionTy {
    /// The definition of `field` in any variant (definitions agree by spec rule).
    #[must_use]
    pub fn field(&self, field: &str) -> Option<&FieldDef> {
        self.variants.values().find_map(|v| v.fields.get(field))
    }
}

/// Record order of a keyed array.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Order {
    /// Base order is kept; added records follow, sorted by key.
    Stable,
    /// Keys are the records' 0-based positions.
    Dense,
}

/// Wire encoding of a table.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Encoding {
    /// JSON array. `key_fields` name the record fields that carry the key
    /// atoms; empty means the key is the position (dense only).
    KeyedArray {
        /// Key-carrying fields, one per key atom.
        key_fields: Vec<String>,
        /// Order rule.
        order: Order,
    },
    /// JSON object keyed by the key's property-name spelling.
    MapObject,
}

/// One class of a slot-keyed table: positions `first..=last` share a schema
/// chosen by position, with no tag in the row.
#[derive(Debug, Clone, PartialEq)]
pub struct SlotClass {
    /// First slot.
    pub first: i64,
    /// Last slot.
    pub last: i64,
    /// Row type for these slots.
    pub row: Ty,
}

/// Row schema of a table.
#[derive(Debug, Clone, PartialEq)]
pub enum Rows {
    /// Every row has one type.
    Uniform(Ty),
    /// The row type depends on the slot key (dense tables only).
    BySlot(Vec<SlotClass>),
}

/// A keyed table.
#[derive(Debug, Clone, PartialEq)]
pub struct TableSpec {
    /// Name used by references and constraints.
    pub name: Option<String>,
    /// Key grammar.
    pub key: KeyTy,
    /// Wire encoding.
    pub encoding: Encoding,
    /// Row schema.
    pub rows: Rows,
    /// Whether `$add` is allowed.
    pub add: bool,
    /// Whether `$delete` is allowed.
    pub delete: bool,
    /// Fewest rows the composed table may hold.
    pub min_rows: u32,
    /// Most rows the composed table may hold; `None` for no limit (equal
    /// to `min_rows` for an exact count).
    pub max_rows: Option<u32>,
}

impl TableSpec {
    /// The row type of `key`.
    #[must_use]
    pub fn row_ty(&self, key: &Key) -> Option<&Ty> {
        match &self.rows {
            Rows::Uniform(ty) => Some(ty),
            Rows::BySlot(classes) => {
                let k = key.as_int()?;
                classes
                    .iter()
                    .find(|c| (c.first..=c.last).contains(&k))
                    .map(|c| &c.row)
            }
        }
    }

    /// Whether table order is positional.
    #[must_use]
    pub fn dense(&self) -> bool {
        matches!(
            self.encoding,
            Encoding::KeyedArray {
                order: Order::Dense,
                ..
            }
        )
    }

    /// Whether the wire keeps a base order that is not key order.
    #[must_use]
    pub fn ordered(&self) -> bool {
        matches!(
            self.encoding,
            Encoding::KeyedArray {
                order: Order::Stable,
                ..
            }
        )
    }
}

/// How a document is stored.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Layout {
    /// One JSON file.
    File,
    /// A directory of JSON files merged into one map-object table.
    Dir,
}

/// How a document handles undeclared struct or union fields in a root pack.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Extras {
    /// Refuse undeclared fields in both root documents and overlays.
    #[default]
    Refuse,
    /// Preserve undeclared non-`$` fields in root documents verbatim,
    /// while still refusing any undeclared field in overlays/patches/`$add`/`$replace`.
    ///
    /// A kept field follows the document's number policy, like an opaque
    /// value. It rides along with its struct on sparse edits and `$replace`
    /// (where values carry identity by field or table key), and drops when a
    /// whole value without item identity is replaced (a union variant switch
    /// or replacing a `Ty::List`). No patch or shorthand expansion may write an
    /// extra, so a diff that changes one or whose replacement value still
    /// holds extras fails.
    KeepFromRoot,
}

/// One pack document.
#[derive(Debug, Clone, PartialEq)]
pub struct DocSpec {
    /// Root type.
    pub root: Ty,
    /// Number policy.
    pub floats: FloatPolicy,
    /// Storage layout.
    pub layout: Layout,
    /// Undeclared fields in root documents.
    pub extras: Extras,
}

impl DocSpec {
    /// The same document with `extras`.
    #[must_use]
    pub fn with_extras(mut self, extras: Extras) -> Self {
        self.extras = extras;
        self
    }
}

/// A byte budget over strings in eagerly loaded tables: the summed UTF-8
/// length of every string its parts reach, plus each part's `per_value`
/// for each string, must not exceed `max_bytes`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Budget {
    /// Name reported when the budget is exceeded.
    pub name: String,
    /// What counts toward it.
    pub parts: Vec<BudgetPart>,
    /// Limit.
    pub max_bytes: u64,
}

/// The strings one table contributes to a [`Budget`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BudgetPart {
    /// Named table whose rows are measured.
    pub table: String,
    /// Field names from a row to the measured strings. A nested table,
    /// list or set reached along the way counts each of its rows, items
    /// or elements.
    pub path: Vec<String>,
    /// Bytes added per string measured (pointer, terminator).
    pub per_value: u64,
}

impl BudgetPart {
    /// The strings of field `field` of every row of `table`.
    #[must_use]
    pub fn field(table: &str, field: &str, per_value: u64) -> Self {
        Self {
            table: table.to_owned(),
            path: vec![field.to_owned()],
            per_value,
        }
    }
}

/// Everything declarative a game tells the engine.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct PackSpec {
    /// Documents by name.
    pub docs: BTreeMap<String, DocSpec>,
    /// Post-merge budgets.
    pub budgets: Vec<Budget>,
}

/// Where a named table lives.
#[derive(Debug, Clone, PartialEq)]
pub struct TableLoc<'a> {
    /// Document name.
    pub doc: &'a str,
    /// Struct fields from the document root to the table.
    pub fields: Vec<&'a str>,
    /// The table.
    pub ty: &'a TableSpec,
}

/// Every named table reachable from a document root through struct fields.
#[must_use]
pub fn named_tables(spec: &PackSpec) -> BTreeMap<&str, TableLoc<'_>> {
    fn walk<'a>(
        doc: &'a str,
        ty: &'a Ty,
        fields: &mut Vec<&'a str>,
        out: &mut BTreeMap<&'a str, TableLoc<'a>>,
    ) {
        match ty {
            Ty::Table(t) => {
                if let Some(name) = &t.name {
                    out.insert(
                        name,
                        TableLoc {
                            doc,
                            fields: fields.clone(),
                            ty: t,
                        },
                    );
                }
            }
            Ty::Struct(st) => {
                for (name, f) in &st.fields {
                    fields.push(name);
                    walk(doc, &f.ty, fields, out);
                    fields.pop();
                }
            }
            _ => {}
        }
    }
    let mut out = BTreeMap::new();
    for (name, doc) in &spec.docs {
        walk(name, &doc.root, &mut Vec::new(), &mut out);
    }
    out
}

/// A spec mistake, found before any pack loads.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SpecError {
    /// Where (document, then type path).
    pub at: Vec<String>,
    /// What.
    pub problem: SpecProblem,
}

/// What is wrong with a spec.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum SpecProblem {
    /// Integer bounds outside `±SAFE_INT` or inverted.
    BadIntBounds,
    /// Float field in an integer-strict document, or bad float bounds.
    BadFloat,
    /// Empty, unsorted, or out-of-range ladder or enum.
    BadClosedSet,
    /// Field name empty or `$`-prefixed.
    BadFieldName,
    /// Union variants disagree on a shared field, carry the tag as a field,
    /// or hold non-writable fields.
    BadUnion,
    /// Set item is not a single-atom primitive.
    BadSetItem,
    /// Grid cell is not a primitive integer type.
    BadGridCell,
    /// Key grammar or key fields inconsistent with the encoding, or a text
    /// atom in a composite key.
    BadKey,
    /// Slot classes overlap, or a slot table is not dense and fixed.
    BadSlots,
    /// Duplicate table name, or a reference to an unknown table.
    BadTableName,
    /// A merged directory document whose root is not a map-object table.
    BadLayout,
    /// A read-only or capability field inside list items: lists are
    /// written whole, so such a field could never be kept.
    UnwritableInList,
    /// A read-only or capability field inside a nullable value: a mod could
    /// null it, and writing it back would need the field it may not write.
    UnwritableInNullable,
    /// An optional field whose value needs a field a mod may not write (a
    /// required read-only or capability field with no declared default):
    /// a mod could `$unset` it, and no `$replace` could write it back.
    UnwritableInOptional,
    /// A declared default that does not decode as its field's type.
    BadDefault,
    /// A string character set that holds no character (a pattern of an
    /// empty class is not portable across regex engines).
    EmptyCharset,
    /// A table whose fewest rows exceed its most.
    BadRowCount,
    /// A budget with no parts, or a part whose path does not lead from a
    /// row to strings.
    BadBudget,
}

mod from_schema;
pub use from_schema::{
    DerivedTy, SchemaDeriveOptions, SchemaFloats, TyUnionError, ty_from_schema, union_ty,
};
mod validate;
pub use validate::validate_spec;
pub(crate) use validate::validate_spec_with;

/// The characters a [`Ty::Str`] may hold: inclusive ranges, kept sorted
/// and merged.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Charset(Vec<(char, char)>);

impl Charset {
    /// Every character of the inclusive `ranges` (a reversed range holds
    /// none).
    #[must_use]
    pub fn ranges(ranges: impl IntoIterator<Item = std::ops::RangeInclusive<char>>) -> Self {
        Self(Vec::new()).with_ranges(ranges)
    }

    /// Every character of the inclusive `range`.
    #[must_use]
    pub fn range(range: std::ops::RangeInclusive<char>) -> Self {
        Self::ranges(std::iter::once(range))
    }

    /// Every character of `chars`.
    #[must_use]
    pub fn chars(chars: &str) -> Self {
        Self::ranges(chars.chars().map(|c| c..=c))
    }

    /// `self` with the inclusive `ranges` added.
    #[must_use]
    pub fn with_ranges(
        mut self,
        ranges: impl IntoIterator<Item = std::ops::RangeInclusive<char>>,
    ) -> Self {
        self.0.extend(
            ranges
                .into_iter()
                .filter(|r| r.start() <= r.end())
                .map(|r| (*r.start(), *r.end())),
        );
        self.0.sort_unstable();
        let mut merged: Vec<(char, char)> = Vec::with_capacity(self.0.len());
        for (lo, hi) in self.0 {
            match merged.last_mut() {
                Some(last) if u32::from(lo) <= u32::from(last.1).saturating_add(1) => {
                    last.1 = last.1.max(hi);
                }
                _ => merged.push((lo, hi)),
            }
        }
        Self(merged)
    }

    /// `self` with every character of `chars` added.
    #[must_use]
    pub fn with_chars(self, chars: &str) -> Self {
        self.with_ranges(chars.chars().map(|c| c..=c))
    }

    /// The ranges, ascending and disjoint.
    #[must_use]
    pub fn as_ranges(&self) -> &[(char, char)] {
        &self.0
    }

    /// Whether the set holds no character.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    /// Whether `c` is in the set.
    #[must_use]
    pub fn contains(&self, c: char) -> bool {
        self.0.iter().any(|&(lo, hi)| (lo..=hi).contains(&c))
    }

    /// The first character of `s` outside the set.
    #[must_use]
    pub fn first_outside(&self, s: &str) -> Option<char> {
        s.chars().find(|&c| !self.contains(c))
    }
}
