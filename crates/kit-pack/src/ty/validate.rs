//! Spec validation: rules that keep the patch language unambiguous and the
//! generated JSON Schema exact.

use super::{
    Access, Encoding, PackSpec, Rows, SpecError, SpecProblem, StructTy, TableSpec, Ty, named_tables,
};
use crate::key::{AtomTy, KeyTy};
use crate::num::{FloatPolicy, SAFE_INT};
use crate::ty::Layout;
use std::collections::BTreeSet;

struct V<'a> {
    floats: FloatPolicy,
    at: Vec<String>,
    tables: &'a BTreeSet<(String, KeyTy)>,
    /// Document families a reference may name (placed by a content spec).
    families: &'a BTreeSet<String>,
}

impl V<'_> {
    fn fail(&self, problem: SpecProblem) -> SpecError {
        SpecError {
            at: self.at.clone(),
            problem,
        }
    }

    fn check(&mut self, ty: &Ty) -> Result<(), SpecError> {
        match ty {
            Ty::Str {
                charset: Some(c), ..
            } if c.is_empty() => Err(self.fail(SpecProblem::EmptyCharset)),
            Ty::Bool | Ty::Str { .. } | Ty::Any => Ok(()),
            Ty::Int { min, max } => {
                if *min < -SAFE_INT || *max > SAFE_INT || min > max {
                    return Err(self.fail(SpecProblem::BadIntBounds));
                }
                Ok(())
            }
            Ty::Float { min, max } => {
                let limit = match self.floats {
                    FloatPolicy::Disallow => return Err(self.fail(SpecProblem::BadFloat)),
                    FloatPolicy::Allow { width } => match width {
                        crate::num::FloatWidth::F32 => f64::from(f32::MAX),
                        crate::num::FloatWidth::F64 => f64::MAX,
                    },
                };
                if !(min.is_finite() && max.is_finite() && min <= max)
                    || *min < -limit
                    || *max > limit
                {
                    return Err(self.fail(SpecProblem::BadFloat));
                }
                Ok(())
            }
            Ty::Enum(vs) => {
                let set: BTreeSet<&String> = vs.iter().collect();
                if vs.is_empty() || set.len() != vs.len() {
                    return Err(self.fail(SpecProblem::BadClosedSet));
                }
                Ok(())
            }
            Ty::Ladder(steps) => {
                if steps.is_empty()
                    || steps.windows(2).any(|w| w[0] >= w[1])
                    || steps.iter().any(|s| s.abs() > SAFE_INT)
                {
                    return Err(self.fail(SpecProblem::BadClosedSet));
                }
                Ok(())
            }
            Ty::Ref { table, key } => {
                let member = self.families.contains(table)
                    && matches!(key.0.as_slice(), [AtomTy::Str { .. }]);
                if !member && !self.tables.contains(&(table.clone(), key.clone())) {
                    return Err(self.fail(SpecProblem::BadTableName));
                }
                Ok(())
            }
            Ty::Nullable(inner) => {
                if matches!(**inner, Ty::Nullable(_)) {
                    return Err(self.fail(SpecProblem::BadFieldName));
                }
                if has_unwritable(inner) {
                    return Err(self.fail(SpecProblem::UnwritableInNullable));
                }
                self.check(inner)
            }
            Ty::Struct(st) => self.check_struct(st, None),
            Ty::Union(u) => {
                if u.variants.is_empty() || u.kind_field.is_empty() || u.kind_field.starts_with('$')
                {
                    return Err(self.fail(SpecProblem::BadUnion));
                }
                for (name, variant) in &u.variants {
                    self.at.push(format!("variant {name}"));
                    for (fname, f) in &variant.fields {
                        let agrees = u
                            .variants
                            .values()
                            .all(|other| other.fields.get(fname).is_none_or(|g| g == f));
                        if !agrees || f.access != Access::Write {
                            return Err(self.fail(SpecProblem::BadUnion));
                        }
                    }
                    self.check_struct(variant, Some(&u.kind_field))?;
                    self.at.pop();
                }
                Ok(())
            }
            Ty::List { item, .. } => {
                if has_unwritable(item) {
                    return Err(self.fail(SpecProblem::UnwritableInList));
                }
                self.check(item)
            }
            Ty::Set(item) => {
                let ok = match &**item {
                    Ty::Int { .. } | Ty::Str { .. } | Ty::Enum(_) | Ty::Ladder(_) => true,
                    Ty::Ref { key, .. } => key.0.len() == 1,
                    _ => false,
                };
                if !ok {
                    return Err(self.fail(SpecProblem::BadSetItem));
                }
                self.check(item)
            }
            Ty::Grid { cell, max_dim } => {
                if !matches!(**cell, Ty::Int { .. } | Ty::Ladder(_)) || *max_dim == 0 {
                    return Err(self.fail(SpecProblem::BadGridCell));
                }
                self.check(cell)
            }
            Ty::Table(t) => self.check_table(t),
        }
    }

    fn check_struct(&mut self, st: &StructTy, tag: Option<&str>) -> Result<(), SpecError> {
        for (name, f) in &st.fields {
            if name.is_empty() || name.starts_with('$') || Some(name.as_str()) == tag {
                return Err(self.fail(SpecProblem::BadFieldName));
            }
            self.at.push(name.clone());
            if !f.required && unrestorable(&f.ty) {
                return Err(self.fail(SpecProblem::UnwritableInOptional));
            }
            self.check(&f.ty)?;
            if let Some(default) = &f.default {
                self.check_default(&f.ty, default)?;
            }
            self.at.pop();
        }
        Ok(())
    }

    /// A default must decode as its field and already be in canonical wire
    /// form, so filling it in never depends on where it is filled in.
    fn check_default(&self, ty: &Ty, default: &serde_json::Value) -> Result<(), SpecError> {
        let cx = crate::wire::Cx {
            floats: self.floats,
            mode: crate::wire::Mode::Base,
            extras: crate::ty::Extras::Refuse,
        };
        match crate::wire::decode(ty, default, &cx) {
            Ok(node) if crate::wire::encode(ty, &node) == *default => Ok(()),
            _ => Err(self.fail(SpecProblem::BadDefault)),
        }
    }

    fn check_table(&mut self, t: &TableSpec) -> Result<(), SpecError> {
        if t.max_rows.is_some_and(|max| max < t.min_rows) {
            return Err(self.fail(SpecProblem::BadRowCount));
        }
        // A text atom may hold `:`, which joins a composite key's atoms,
        // so it only keys a table on its own.
        let composite = t.key.0.len() > 1;
        let key_ok = !t.key.0.is_empty()
            && t.key.0.iter().all(|a| match a {
                AtomTy::Int { digits } => (1..=15).contains(digits),
                AtomTy::Str { max_len } => *max_len >= 1,
                AtomTy::Text { max_len } => *max_len >= 1 && !composite,
            });
        if !key_ok {
            return Err(self.fail(SpecProblem::BadKey));
        }
        if let Encoding::KeyedArray { key_fields, .. } = &t.encoding {
            if t.dense() {
                if !matches!(t.key.0.as_slice(), [AtomTy::Int { .. }]) || key_fields.len() > 1 {
                    return Err(self.fail(SpecProblem::BadKey));
                }
            } else if key_fields.len() != t.key.0.len() {
                return Err(self.fail(SpecProblem::BadKey));
            }
            if !key_fields.is_empty() {
                let row_tys: Vec<&Ty> = match &t.rows {
                    Rows::Uniform(ty) => vec![ty],
                    Rows::BySlot(c) => c.iter().map(|c| &c.row).collect(),
                };
                for ty in row_tys {
                    let clash = match ty {
                        Ty::Struct(st) => key_fields.iter().any(|k| st.fields.contains_key(k)),
                        Ty::Union(u) => key_fields.iter().any(|k| {
                            *k == u.kind_field
                                || u.variants.values().any(|v| v.fields.contains_key(k))
                        }),
                        _ => true,
                    };
                    if clash {
                        return Err(self.fail(SpecProblem::BadKey));
                    }
                }
            }
        }
        match &t.rows {
            Rows::Uniform(ty) => self.check(ty),
            Rows::BySlot(classes) => {
                if !t.dense() || t.add || t.delete || classes.is_empty() {
                    return Err(self.fail(SpecProblem::BadSlots));
                }
                let mut sorted: Vec<_> = classes.iter().collect();
                sorted.sort_by_key(|c| c.first);
                let contiguous = sorted.first().is_some_and(|c| c.first == 0)
                    && sorted.windows(2).all(|w| w[0].last + 1 == w[1].first)
                    && sorted.iter().all(|c| c.first <= c.last);
                if !contiguous {
                    return Err(self.fail(SpecProblem::BadSlots));
                }
                for c in classes {
                    self.check(&c.row)?;
                }
                Ok(())
            }
        }
    }
}

/// Validates a spec: every reference names a table with its key grammar.
///
/// # Errors
///
/// The first rule the spec breaks.
pub fn validate_spec(spec: &PackSpec) -> Result<(), SpecError> {
    validate_spec_with(spec, &BTreeSet::new())
}

/// [`validate_spec`], where a reference may also name one of `families`
/// (the content spec's [`Placement::EachFile`](crate::content::Placement)
/// documents) with a single string key: the member's file stem.
pub(crate) fn validate_spec_with(
    spec: &PackSpec,
    families: &BTreeSet<String>,
) -> Result<(), SpecError> {
    let named = named_tables(spec);
    let mut seen = BTreeSet::new();
    let mut count = 0;
    count_names(spec, &mut count);
    if count != named.len() {
        return Err(SpecError {
            at: Vec::new(),
            problem: SpecProblem::BadTableName,
        });
    }
    let tables: BTreeSet<(String, KeyTy)> = named
        .iter()
        .map(|(n, loc)| ((*n).to_owned(), loc.ty.key.clone()))
        .collect();
    for (name, doc) in &spec.docs {
        if doc.layout == Layout::Dir
            && !matches!(&doc.root, Ty::Table(t) if t.encoding == Encoding::MapObject)
        {
            return Err(SpecError {
                at: vec![name.clone()],
                problem: SpecProblem::BadLayout,
            });
        }
        let mut v = V {
            floats: doc.floats,
            at: vec![name.clone()],
            tables: &tables,
            families,
        };
        v.check(&doc.root)?;
        seen.insert(name);
    }
    for b in &spec.budgets {
        if b.parts.is_empty() {
            return Err(SpecError {
                at: vec![b.name.clone()],
                problem: SpecProblem::BadBudget,
            });
        }
        for part in &b.parts {
            let Some(loc) = named.get(part.table.as_str()) else {
                return Err(SpecError {
                    at: vec![b.name.clone(), part.table.clone()],
                    problem: SpecProblem::BadTableName,
                });
            };
            if !measure_rows(&loc.ty.rows, &part.path) {
                let mut at = vec![b.name.clone(), part.table.clone()];
                at.extend(part.path.iter().cloned());
                return Err(SpecError {
                    at,
                    problem: SpecProblem::BadBudget,
                });
            }
        }
    }
    Ok(())
}

/// A budget follows the same path through every row. The slots may
/// differ in other fields or use different limits on the strings.
fn measure_rows(rows: &Rows, path: &[String]) -> bool {
    match rows {
        Rows::Uniform(row) => measures_strings(row, path),
        Rows::BySlot(classes) => classes.iter().all(|slot| measures_strings(&slot.row, path)),
    }
}

/// Follow the containers that the value walker in `constraints` visits.
fn measures_strings(ty: &Ty, path: &[String]) -> bool {
    match ty {
        Ty::Nullable(inner) | Ty::Set(inner) | Ty::List { item: inner, .. } => {
            measures_strings(inner, path)
        }
        Ty::Table(table) => measure_rows(&table.rows, path),
        Ty::Struct(st) => path.split_first().is_some_and(|(field, rest)| {
            st.fields
                .get(field)
                .is_some_and(|f| measures_strings(&f.ty, rest))
        }),
        Ty::Str { .. } => path.is_empty(),
        _ => false,
    }
}

fn count_names(spec: &PackSpec, count: &mut usize) {
    fn walk(ty: &Ty, count: &mut usize) {
        match ty {
            Ty::Table(t) => {
                if t.name.is_some() {
                    *count += 1;
                }
            }
            Ty::Struct(st) => st.fields.values().for_each(|f| walk(&f.ty, count)),
            _ => {}
        }
    }
    spec.docs.values().for_each(|d| walk(&d.root, count));
}

/// Whether any field reachable inside `ty` is not plainly writable.
fn has_unwritable(ty: &Ty) -> bool {
    let fields = |st: &StructTy| {
        st.fields
            .values()
            .any(|f| f.access != Access::Write || has_unwritable(&f.ty))
    };
    match ty {
        Ty::Nullable(inner) => has_unwritable(inner),
        Ty::Struct(st) => fields(st),
        Ty::Union(u) => u.variants.values().any(fields),
        Ty::List { item, .. } => has_unwritable(item),
        Ty::Table(t) => match &t.rows {
            Rows::Uniform(row) => has_unwritable(row),
            Rows::BySlot(classes) => classes.iter().any(|c| has_unwritable(&c.row)),
        },
        _ => false,
    }
}

/// Whether a complete value of `ty` written by a patch needs a field some
/// mod may not write: a required read-only or capability field without a
/// default, directly or inside a required struct or union field. Nullable
/// values are refused whole ([`SpecProblem::UnwritableInNullable`]).
fn unrestorable(ty: &Ty) -> bool {
    let fields = |st: &StructTy| {
        st.fields.values().any(|f| {
            f.required
                && match f.access {
                    Access::Write => unrestorable(&f.ty),
                    Access::ReadOnly | Access::Capability(_) => f.default.is_none(),
                }
        })
    };
    match ty {
        Ty::Struct(st) => fields(st),
        Ty::Union(u) => u.variants.values().any(fields),
        _ => false,
    }
}
