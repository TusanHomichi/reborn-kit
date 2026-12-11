//! Post-merge checks that only make sense once every mod has applied:
//! typed cross-references and cross-record aggregate budgets.

use crate::apply::History;
use crate::compose::Pack;
use crate::error::Seg;
use crate::key::Key;
use crate::node::{Node, Table};
use crate::num::{FloatPolicy, FloatWidth};
use crate::provenance::Ledger;
use crate::ty::{PackSpec, TableLoc, Ty, named_tables};
use serde_json::Value;
use std::collections::BTreeMap;

/// A record that contributes to a budget.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Contributor {
    /// Record key.
    pub key: Key,
    /// Bytes it uses, overhead included.
    pub bytes: u64,
    /// Mod whose write determined the field; `None` means base data, or
    /// provenance was off.
    pub writer: Option<String>,
}

/// A post-merge violation.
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
    /// An aggregate budget exceeded.
    BudgetExceeded {
        /// Table.
        table: String,
        /// Field.
        field: String,
        /// Bytes used.
        total: u64,
        /// Limit.
        max: u64,
        /// Every contributing record, largest first.
        contributors: Vec<Contributor>,
    },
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

fn table_at<'n>(pack: &'n Pack, loc: &TableLoc<'_>) -> Option<&'n Table> {
    table_in(pack.docs.get(loc.doc)?, loc)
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
    check_with(cx, &|_, _| None)
}

/// [`check`], resolving family references with `members`.
pub(crate) fn check_with(cx: &CheckCx<'_>, members: Members<'_>) -> Vec<Violation> {
    let named = named_tables(cx.spec);
    let name_of = |ix: u32| cx.order.get(ix as usize).cloned();
    let mut out = Vec::new();
    for (doc_name, doc) in &cx.spec.docs {
        if let Some(node) = cx.pack.docs.get(doc_name) {
            out.extend(dangling_refs(
                &named,
                members,
                doc_name,
                &doc.root,
                node,
                &|d| cx.pack.docs.get(d),
                cx.history,
                cx.order,
            ));
        }
    }
    for b in &cx.spec.budgets {
        let Some(loc) = named.get(b.table.as_str()) else {
            continue;
        };
        let Some(table) = table_at(cx.pack, loc) else {
            continue;
        };
        let base_path = table_path(loc);
        let mut contributors = Vec::new();
        for (key, row) in &table.rows {
            let Node::Struct(m) = row else { continue };
            let Some(Node::Prim(Value::String(s))) = m.get(&b.field) else {
                continue;
            };
            let mut path = base_path.clone();
            path.push(Seg::Key(key.clone()));
            path.push(Seg::Field(b.field.clone()));
            let writer = cx
                .ledger
                .and_then(|l| l.last_writer(&path))
                .and_then(name_of);
            contributors.push(Contributor {
                key: key.clone(),
                bytes: s.len() as u64 + b.per_record,
                writer,
            });
        }
        let total: u64 = contributors.iter().map(|c| c.bytes).sum();
        if total > b.max_bytes {
            contributors.sort_by(|a, c| c.bytes.cmp(&a.bytes).then_with(|| a.key.cmp(&c.key)));
            out.push(Violation::BudgetExceeded {
                table: b.table.clone(),
                field: b.field.clone(),
                total,
                max: b.max_bytes,
                contributors,
            });
        }
    }
    out
}
