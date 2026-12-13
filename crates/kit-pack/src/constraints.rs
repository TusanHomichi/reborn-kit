//! Checks that only make sense once mods have applied: typed
//! cross-references and byte budgets over every eager document, row
//! counts of each composed table, and a game's own rules.

use crate::apply::History;
use crate::compose::Pack;
use crate::error::Seg;
use crate::key::{Atom, Key};
use crate::node::{Node, Table};
use crate::num::{FloatPolicy, FloatWidth};
use crate::provenance::Ledger;
use crate::ty::{BudgetPart, PackSpec, TableLoc, Ty, named_tables};
use serde_json::Value;
use std::collections::BTreeMap;

/// A string that contributes to a budget.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Contributor {
    /// Where the string is.
    pub at: Vec<Seg>,
    /// Bytes it uses, overhead included.
    pub bytes: u64,
    /// Mod whose write determined the field; `None` means base data, or
    /// provenance was off.
    pub writer: Option<String>,
}

/// A post-merge violation.
///
/// New kinds may come in a minor release, so a match outside this crate
/// needs a wildcard arm; one naming every kind does not compile:
#[doc = concat!("```compile_fail,E0004\n", include_str!("non_exhaustive/violation.rs"), "```")]
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum Violation {
    /// A reference to a record that does not exist after merge.
    DanglingRef {
        /// Where the reference is.
        at: Vec<Seg>,
        /// Target table.
        table: String,
        /// Missing key.
        key: Key,
        /// Mod that deleted the target, if one did.
        deleted_by: Option<String>,
    },
    /// A byte budget exceeded.
    BudgetExceeded {
        /// The budget's name.
        budget: String,
        /// Bytes used.
        total: u64,
        /// Limit.
        max: u64,
        /// Every contributing string, largest first.
        contributors: Vec<Contributor>,
    },
    /// A composed table holding fewer or more rows than its spec allows.
    RowCount {
        /// Where the table is.
        at: Vec<Seg>,
        /// Rows it holds.
        rows: usize,
        /// Fewest allowed.
        min: u32,
        /// Most allowed, if limited.
        max: Option<u32>,
    },
    /// A game's own rule failed ([`crate::loader::Rule`]).
    Rule {
        /// Where.
        at: Vec<Seg>,
        /// What is wrong, in the rule's words.
        message: String,
    },
}

impl std::fmt::Display for Violation {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::DanglingRef {
                table,
                key,
                deleted_by,
                ..
            } => {
                write!(f, "`{table}` has no `{}`", key.name())?;
                match deleted_by {
                    Some(by) => write!(f, " (`{by}` deleted it)"),
                    None => Ok(()),
                }
            }
            Self::BudgetExceeded {
                budget, total, max, ..
            } => write!(f, "budget `{budget}` needs {total} bytes, over its {max}"),
            Self::RowCount { rows, min, max, .. } => {
                let s = if *rows == 1 { "" } else { "s" };
                write!(f, "the table has {rows} row{s}, ")?;
                match max {
                    Some(max) if max == min => write!(f, "not {min}"),
                    Some(max) => write!(f, "not {min} to {max}"),
                    None => write!(f, "fewer than {min}"),
                }
            }
            Self::Rule { message, .. } => f.write_str(message),
        }
    }
}

/// Inputs for [`check`].
pub struct CheckCx<'a> {
    /// The spec.
    pub spec: &'a PackSpec,
    /// The composed pack.
    pub pack: &'a Pack,
    /// Semantic history of the composition.
    pub history: &'a History,
    /// Write ledger, when provenance was on.
    pub ledger: Option<&'a Ledger>,
    /// Mod ids by load position.
    pub order: &'a [String],
}

/// The table `loc` names inside its document's composed root `doc`.
pub(crate) fn table_in<'n>(doc: &'n Node, loc: &TableLoc<'_>) -> Option<&'n Table> {
    let mut node = doc;
    for f in &loc.fields {
        node = match node {
            Node::Struct(m) => m.get(*f)?,
            _ => return None,
        };
    }
    match node {
        Node::Table(t) => Some(t),
        _ => None,
    }
}

fn table_path(loc: &TableLoc<'_>) -> Vec<Seg> {
    let mut p = vec![Seg::Doc(loc.doc.to_owned())];
    p.extend(loc.fields.iter().map(|f| Seg::Field((*f).to_owned())));
    p
}

struct Ref {
    at: Vec<Seg>,
    table: String,
    key: Key,
}

fn collect_refs(ty: &Ty, node: &Node, path: &mut Vec<Seg>, out: &mut Vec<Ref>) {
    let lenient = FloatPolicy::Allow {
        width: FloatWidth::F64,
    };
    match (ty, node) {
        (Ty::Ref { table, key }, Node::Prim(v)) if !v.is_null() => {
            if let Ok(k) = key.parse_value(v, lenient) {
                out.push(Ref {
                    at: path.clone(),
                    table: table.clone(),
                    key: k,
                });
            }
        }
        (Ty::Nullable(inner), n) => collect_refs(inner, n, path, out),
        (Ty::Struct(st), Node::Struct(m)) => {
            for (k, child) in m {
                if let Some(f) = st.fields.get(k) {
                    path.push(Seg::Field(k.clone()));
                    collect_refs(&f.ty, child, path, out);
                    path.pop();
                }
            }
        }
        (Ty::Union(u), Node::Struct(m)) => {
            for (k, child) in m {
                if let Some(f) = u.field(k) {
                    path.push(Seg::Field(k.clone()));
                    collect_refs(&f.ty, child, path, out);
                    path.pop();
                }
            }
        }
        (Ty::List { item, .. }, Node::List(items)) => {
            for (i, child) in items.iter().enumerate() {
                path.push(Seg::Index(i));
                collect_refs(item, child, path, out);
                path.pop();
            }
        }
        (Ty::Set(item), Node::Set(atoms)) => {
            if let Ty::Ref { table, .. } = &**item {
                for a in atoms {
                    out.push(Ref {
                        at: path.clone(),
                        table: table.clone(),
                        key: Key(vec![a.clone()]),
                    });
                }
            }
        }
        (Ty::Table(t), Node::Table(table)) => {
            for (key, row) in &table.rows {
                if let Some(row_ty) = t.row_ty(key) {
                    path.push(Seg::Key(key.clone()));
                    collect_refs(row_ty, row, path, out);
                    path.pop();
                }
            }
        }
        _ => {}
    }
}

/// Whether family `.0` has member `.1`; `None` when `.0` is no family.
pub(crate) type Members<'a> = &'a dyn Fn(&str, &Key) -> Option<bool>;

/// Every reference in document `doc` (root type `root`, composed as
/// `node`) whose target is missing: a row of its named table, read from
/// the documents `docs` finds, or a member of the family `members` knows.
/// A missing target document makes every reference into it dangle, so
/// callers check only a whole merged state.
#[allow(clippy::too_many_arguments, reason = "the parts of one check context")]
pub(crate) fn dangling_refs<'n>(
    named: &BTreeMap<&str, TableLoc<'_>>,
    members: Members<'_>,
    doc: &str,
    root: &Ty,
    node: &Node,
    docs: &dyn Fn(&str) -> Option<&'n Node>,
    history: &History,
    order: &[String],
) -> Vec<Violation> {
    let mut refs = Vec::new();
    collect_refs(root, node, &mut vec![Seg::Doc(doc.to_owned())], &mut refs);
    refs.into_iter()
        .filter_map(|r| {
            let loc = named.get(r.table.as_str());
            let present = match loc {
                Some(loc) => docs(loc.doc)
                    .and_then(|d| table_in(d, loc))
                    .is_some_and(|t| t.rows.contains_key(&r.key)),
                // The spec admits only tables and families as targets.
                None => members(&r.table, &r.key)?,
            };
            if present {
                return None;
            }
            let deleted_by = loc
                .and_then(|loc| history.deleted_by(&table_path(loc), &r.key))
                .and_then(|ix| order.get(ix as usize).cloned());
            Some(Violation::DanglingRef {
                at: r.at,
                table: r.table,
                key: r.key,
                deleted_by,
            })
        })
        .collect()
}

/// Runs every post-merge check of a pack spec: references into tables and
/// budgets. References into content-spec families are the loader's, which
/// knows their members.
#[must_use]
pub fn check(cx: &CheckCx<'_>) -> Vec<Violation> {
    let mut violations = Vec::new();
    check_with(cx, &|_, _| None, |v, _| violations.push(v));
    violations
}

/// [`check`], resolving family references with `members`.
/// Only budget violations carry the spec index. Budget names are for
/// display and need not be unique.
pub(crate) fn check_with(
    cx: &CheckCx<'_>,
    members: Members<'_>,
    mut report: impl FnMut(Violation, Option<usize>),
) {
    let named = named_tables(cx.spec);
    let name_of = |ix: u32| cx.order.get(ix as usize).cloned();
    for (doc_name, doc) in &cx.spec.docs {
        if let Some(node) = cx.pack.docs.get(doc_name) {
            for violation in dangling_refs(
                &named,
                members,
                doc_name,
                &doc.root,
                node,
                &|d| cx.pack.docs.get(d),
                cx.history,
                cx.order,
            ) {
                report(violation, None);
            }
        }
    }
    for (index, b) in cx.spec.budgets.iter().enumerate() {
        let mut contributors = Vec::new();
        for part in &b.parts {
            let Some(loc) = named.get(part.table.as_str()) else {
                continue;
            };
            // An absent optional document holds nothing to count.
            let Some(node) = cx.pack.docs.get(loc.doc) else {
                continue;
            };
            contributors.extend(charges(node, loc, part).into_iter().map(|(at, bytes)| {
                let writer = cx.ledger.and_then(|l| l.last_writer(&at)).and_then(name_of);
                Contributor { at, bytes, writer }
            }));
        }
        let total: u64 = contributors.iter().map(|c| c.bytes).sum();
        if total > b.max_bytes {
            contributors.sort_by(|a, c| c.bytes.cmp(&a.bytes).then_with(|| a.at.cmp(&c.at)));
            report(
                Violation::BudgetExceeded {
                    budget: b.name.clone(),
                    total,
                    max: b.max_bytes,
                    contributors,
                },
                Some(index),
            );
        }
    }
}

/// The same string costs drive both the final verdict and the per-layer
/// changes used to locate an overrun.
pub(crate) fn charges(node: &Node, loc: &TableLoc<'_>, part: &BudgetPart) -> Vec<(Vec<Seg>, u64)> {
    let mut found = Vec::new();
    if let Some(table) = table_in(node, loc) {
        let mut at = table_path(loc);
        for (key, row) in &table.rows {
            at.push(Seg::Key(key.clone()));
            measure(row, &part.path, &mut at, &mut found);
            at.pop();
        }
        for (_, len) in &mut found {
            *len += part.per_value;
        }
    }
    found
}

/// Every string `path` reaches from `node` (a table's rows, a list's
/// items and a set's elements each in turn), with its UTF-8 length.
fn measure(node: &Node, path: &[String], at: &mut Vec<Seg>, out: &mut Vec<(Vec<Seg>, u64)>) {
    match node {
        Node::Table(t) => {
            for (key, row) in &t.rows {
                at.push(Seg::Key(key.clone()));
                measure(row, path, at, out);
                at.pop();
            }
        }
        Node::List(items) => {
            for (i, item) in items.iter().enumerate() {
                at.push(Seg::Index(i));
                measure(item, path, at, out);
                at.pop();
            }
        }
        Node::Set(atoms) if path.is_empty() => {
            for atom in atoms {
                if let Atom::Str(s) = atom {
                    let mut here = at.clone();
                    here.push(Seg::Elem(atom.clone()));
                    out.push((here, s.len() as u64));
                }
            }
        }
        Node::Prim(Value::String(s)) if path.is_empty() => out.push((at.clone(), s.len() as u64)),
        Node::Struct(fields) => {
            if let Some((field, rest)) = path.split_first()
                && let Some(child) = fields.get(field)
            {
                at.push(Seg::Field(field.clone()));
                measure(child, rest, at, out);
                at.pop();
            }
        }
        _ => {}
    }
}

/// Every table of document `doc` (root type `root`, composed as `node`),
/// nested ones in each row included, holding fewer or more rows than its
/// spec allows.
pub(crate) fn row_counts(doc: &str, root: &Ty, node: &Node) -> Vec<Violation> {
    fn walk(ty: &Ty, node: &Node, at: &mut Vec<Seg>, out: &mut Vec<Violation>) {
        match (ty, node) {
            (Ty::Nullable(inner), n) => walk(inner, n, at, out),
            (Ty::Struct(st), Node::Struct(m)) => {
                for (k, child) in m {
                    if let Some(f) = st.fields.get(k) {
                        at.push(Seg::Field(k.clone()));
                        walk(&f.ty, child, at, out);
                        at.pop();
                    }
                }
            }
            (Ty::Union(u), Node::Struct(m)) => {
                for (k, child) in m {
                    if let Some(f) = u.field(k) {
                        at.push(Seg::Field(k.clone()));
                        walk(&f.ty, child, at, out);
                        at.pop();
                    }
                }
            }
            (Ty::List { item, .. }, Node::List(items)) => {
                for (i, child) in items.iter().enumerate() {
                    at.push(Seg::Index(i));
                    walk(item, child, at, out);
                    at.pop();
                }
            }
            (Ty::Table(t), Node::Table(table)) => {
                let rows = table.rows.len();
                let few = rows < t.min_rows as usize;
                let many = t.max_rows.is_some_and(|max| rows > max as usize);
                if few || many {
                    out.push(Violation::RowCount {
                        at: at.clone(),
                        rows,
                        min: t.min_rows,
                        max: t.max_rows,
                    });
                }
                for (key, row) in &table.rows {
                    if let Some(row_ty) = t.row_ty(key) {
                        at.push(Seg::Key(key.clone()));
                        walk(row_ty, row, at, out);
                        at.pop();
                    }
                }
            }
            _ => {}
        }
    }
    let mut out = Vec::new();
    walk(root, node, &mut vec![Seg::Doc(doc.to_owned())], &mut out);
    out
}
