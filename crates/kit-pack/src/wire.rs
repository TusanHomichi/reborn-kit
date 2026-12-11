//! Wire codec: JSON to [`Node`] and back, for base data and for complete
//! values inside patches (`$replace`, `$add`, tagged union switches).

use crate::error::{Expected, PatchError, PatchErrorKind, Result, Seg};
use crate::key::{Atom, AtomTy, Key};
use crate::node::{Node, Table};
use crate::num::{FloatPolicy, SAFE_INT, float_value, read_float, read_int};
use crate::ty::{Access, Charset, Encoding, Extras, FieldDef, StructTy, TableSpec, Ty};
use serde_json::{Map, Value};
use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet};

/// Whether a value is base data or a complete value written by a patch.
#[derive(Debug, Clone, Copy)]
pub enum Mode<'a> {
    /// Base data: every field may appear.
    Base,
    /// A patch holding these capabilities: non-writable fields must be
    /// absent and are carried over from the value being replaced.
    Patch(&'a BTreeSet<String>),
}

/// Decode context.
#[derive(Debug, Clone, Copy)]
pub struct Cx<'a> {
    /// Number policy of the document.
    pub floats: FloatPolicy,
    /// Base or patch.
    pub mode: Mode<'a>,
    /// Undeclared fields in base data; patches refuse them whatever this
    /// says.
    pub extras: Extras,
}

impl Cx<'_> {
    /// The value a complete value gets for an absent field: a declared
    /// default in patch mode, nothing in base mode.
    fn default_for<'f>(&self, f: &'f FieldDef) -> Option<&'f Value> {
        match self.mode {
            Mode::Base => None,
            Mode::Patch(caps) => f.default.as_ref().filter(|_| f.writable(caps)),
        }
    }

    /// Whether an undeclared field is kept verbatim (root base data of a
    /// document that keeps extras) rather than refused.
    fn keeps_extras(&self) -> bool {
        matches!(self.mode, Mode::Base) && self.extras == Extras::KeepFromRoot
    }

    fn requires(&self, f: &FieldDef) -> bool {
        f.required
            && match self.mode {
                Mode::Base => true,
                Mode::Patch(caps) => f.writable(caps) && f.default.is_none(),
            }
    }
}

fn prim(v: &Value) -> Node {
    Node::Prim(v.clone())
}

/// Reads a closed-ladder value.
pub(crate) fn read_ladder(
    steps: &[i64],
    v: &Value,
    floats: FloatPolicy,
) -> Result<i64, PatchErrorKind> {
    let value = read_int(v, -SAFE_INT, SAFE_INT, floats)?;
    match steps.binary_search(&value) {
        Ok(_) => Ok(value),
        Err(at) => Err(PatchErrorKind::NotOnLadder {
            value,
            below: at.checked_sub(1).map(|i| steps[i]),
            above: steps.get(at).copied(),
        }),
    }
}

/// Reads a string of at most `max_chars` characters, each in `charset`.
fn read_str<'v>(
    max_chars: u32,
    charset: Option<&Charset>,
    v: &'v Value,
) -> Result<&'v str, PatchErrorKind> {
    let Value::String(s) = v else {
        return Err(PatchErrorKind::WrongType(Expected::String));
    };
    if s.chars().count() > max_chars as usize {
        return Err(PatchErrorKind::TooLong);
    }
    match charset.and_then(|c| c.first_outside(s)) {
        Some(c) => Err(PatchErrorKind::OutsideCharset(c)),
        None => Ok(s),
    }
}

/// Reads one primitive set element.
pub(crate) fn read_atom(item: &Ty, v: &Value, floats: FloatPolicy) -> Result<Atom, PatchErrorKind> {
    match item {
        Ty::Int { min, max } => read_int(v, *min, *max, floats).map(Atom::Int),
        Ty::Ladder(steps) => read_ladder(steps, v, floats).map(Atom::Int),
        Ty::Str { max_chars, charset } => {
            read_str(*max_chars, charset.as_ref(), v).map(|s| Atom::Str(s.to_owned()))
        }
        Ty::Enum(vs) => match v {
            Value::String(s) if vs.contains(s) => Ok(Atom::Str(s.clone())),
            Value::String(_) => Err(PatchErrorKind::UnknownEnum),
            _ => Err(PatchErrorKind::WrongType(Expected::String)),
        },
        Ty::Ref { key, .. } => key
            .parse_value(v, floats)
            .map(|mut k| k.0.pop().unwrap_or(Atom::Int(0))),
        _ => Err(PatchErrorKind::WrongType(Expected::Integer)),
    }
}

/// Decodes `v` as `ty`, validating and canonicalizing it.
///
/// # Errors
///
/// The first violation, at its path.
pub fn decode(ty: &Ty, v: &Value, cx: &Cx<'_>) -> Result<Node> {
    match ty {
        Ty::Bool => match v {
            Value::Bool(_) => Ok(prim(v)),
            _ => Err(PatchErrorKind::WrongType(Expected::Bool).into()),
        },
        Ty::Int { min, max } => Ok(Node::Prim(Value::from(read_int(v, *min, *max, cx.floats)?))),
        Ty::Float { min, max } => match cx.floats {
            FloatPolicy::Allow { width } => {
                Ok(Node::Prim(float_value(read_float(v, *min, *max, width)?)))
            }
            FloatPolicy::Disallow => Err(PatchErrorKind::WrongType(Expected::Integer).into()),
        },
        Ty::Str { max_chars, charset } => {
            read_str(*max_chars, charset.as_ref(), v)?;
            Ok(prim(v))
        }
        Ty::Enum(_) => read_atom(ty, v, cx.floats)
            .map(|_| prim(v))
            .map_err(PatchError::from),
        Ty::Ladder(steps) => Ok(Node::Prim(Value::from(read_ladder(steps, v, cx.floats)?))),
        Ty::Ref { key, .. } => Ok(Node::Prim(key.parse_value(v, cx.floats)?.to_json())),
        Ty::Nullable(inner) => {
            if v.is_null() {
                Ok(Node::Prim(Value::Null))
            } else {
                decode(inner, v, cx)
            }
        }
        Ty::Struct(st) => {
            let obj = v
                .as_object()
                .ok_or(PatchErrorKind::WrongType(Expected::Object))?;
            Ok(Node::Struct(decode_fields(st, obj, None, cx)?))
        }
        Ty::Union(u) => {
            let obj = v
                .as_object()
                .ok_or(PatchErrorKind::WrongType(Expected::Object))?;
            let tag = match obj.get(&u.kind_field) {
                None => return Err(PatchErrorKind::MissingField(u.kind_field.clone()).into()),
                Some(Value::String(s)) => s,
                Some(_) => {
                    return Err(PatchError::new(PatchErrorKind::WrongType(Expected::String))
                        .at(Seg::Field(u.kind_field.clone())));
                }
            };
            let variant = u
                .variants
                .get(tag)
                .ok_or_else(|| PatchErrorKind::UnknownVariant(tag.clone()))?;
            let mut fields = decode_fields(variant, obj, Some(&u.kind_field), cx)?;
            fields.insert(u.kind_field.clone(), Node::Prim(Value::String(tag.clone())));
            Ok(Node::Struct(fields))
        }
        Ty::List { item, max_items } => {
            let arr = v
                .as_array()
                .ok_or(PatchErrorKind::WrongType(Expected::Array))?;
            if arr.len() > *max_items as usize {
                return Err(PatchErrorKind::TooManyItems.into());
            }
            arr.iter()
                .enumerate()
                .map(|(i, x)| decode(item, x, cx).map_err(|e| e.at(Seg::Index(i))))
                .collect::<Result<Vec<_>>>()
                .map(Node::List)
        }
        Ty::Set(item) => {
            let arr = v
                .as_array()
                .ok_or(PatchErrorKind::WrongType(Expected::Array))?;
            let mut set = BTreeSet::new();
            for (i, x) in arr.iter().enumerate() {
                let atom = read_atom(item, x, cx.floats)
                    .map_err(|e| PatchError::new(e).at(Seg::Index(i)))?;
                if !set.insert(atom) {
                    return Err(PatchError::new(PatchErrorKind::DuplicateElement).at(Seg::Index(i)));
                }
            }
            Ok(Node::Set(set))
        }
        Ty::Grid { cell, max_dim } => {
            let rows = v
                .as_array()
                .ok_or(PatchErrorKind::WrongType(Expected::Array))?;
            if rows.len() > *max_dim as usize {
                return Err(PatchErrorKind::TooManyItems.into());
            }
            let mut out = Vec::with_capacity(rows.len());
            for (r, row) in rows.iter().enumerate() {
                let cells = row.as_array().ok_or_else(|| {
                    PatchError::new(PatchErrorKind::WrongType(Expected::Array)).at(Seg::Index(r))
                })?;
                if cells.len() > *max_dim as usize {
                    return Err(PatchError::new(PatchErrorKind::TooManyItems).at(Seg::Index(r)));
                }
                let mut decoded = Vec::with_capacity(cells.len());
                for (c, x) in cells.iter().enumerate() {
                    match decode(cell, x, cx) {
                        Ok(Node::Prim(p)) => decoded.push(p),
                        Ok(_) => return Err(PatchErrorKind::WrongType(Expected::Integer).into()),
                        Err(e) => return Err(e.at(Seg::Index(c)).at(Seg::Index(r))),
                    }
                }
                out.push(decoded);
            }
            Ok(Node::Grid(out))
        }
        Ty::Table(t) => decode_table(t, v, cx, None).map(Node::Table),
        Ty::Any => {
            check_any(v, cx.floats)?;
            Ok(Node::Any(v.clone()))
        }
    }
}

fn check_any(v: &Value, floats: FloatPolicy) -> Result<()> {
    match v {
        Value::Number(n)
            if floats == FloatPolicy::Disallow && n.as_i64().is_none() && n.as_u64().is_none() =>
        {
            let f = n.as_f64().unwrap_or(f64::NAN);
            Err(if f.is_finite() && f.fract() == 0.0 {
                PatchErrorKind::IntegralFloat
            } else {
                PatchErrorKind::NotAnInteger
            }
            .into())
        }
        Value::Array(items) => items
            .iter()
            .enumerate()
            .try_for_each(|(i, x)| check_any(x, floats).map_err(|e| e.at(Seg::Index(i)))),
        Value::Object(obj) => obj.iter().try_for_each(|(k, x)| {
            if k.starts_with('$') {
                return Err(PatchError::new(PatchErrorKind::ReservedKey(k.clone())));
            }
            check_any(x, floats).map_err(|e| e.at(Seg::Field(k.clone())))
        }),
        _ => Ok(()),
    }
}

fn not_writable(name: &str, access: &Access) -> PatchErrorKind {
    match access {
        Access::Capability(c) => PatchErrorKind::MissingCapability {
            field: name.to_owned(),
            capability: c.clone(),
        },
        _ => PatchErrorKind::ReadOnlyField(name.to_owned()),
    }
}

pub(crate) fn decode_fields(
    st: &StructTy,
    obj: &Map<String, Value>,
    skip: Option<&str>,
    cx: &Cx<'_>,
) -> Result<BTreeMap<String, Node>> {
    let mut out = BTreeMap::new();
    for (k, val) in obj {
        if skip == Some(k.as_str()) {
            continue;
        }
        if k.starts_with('$') {
            return Err(PatchErrorKind::ReservedKey(k.clone()).into());
        }
        let Some(f) = st.fields.get(k) else {
            if !cx.keeps_extras() {
                return Err(PatchErrorKind::UnknownField(k.clone()).into());
            }
            check_any(val, cx.floats).map_err(|e| e.at(Seg::Field(k.clone())))?;
            out.insert(k.clone(), Node::Any(val.clone()));
            continue;
        };
        if let Mode::Patch(caps) = cx.mode
            && !f.writable(caps)
        {
            return Err(not_writable(k, &f.access).into());
        }
        let node = decode(&f.ty, val, cx).map_err(|e| e.at(Seg::Field(k.clone())))?;
        out.insert(k.clone(), node);
    }
    for (name, f) in &st.fields {
        if out.contains_key(name) {
            continue;
        }
        if let Some(default) = cx.default_for(f) {
            let node = decode(&f.ty, default, cx).map_err(|e| e.at(Seg::Field(name.clone())))?;
            out.insert(name.clone(), node);
        } else if cx.requires(f) {
            return Err(PatchErrorKind::MissingField(name.clone()).into());
        }
    }
    Ok(out)
}

fn record_key<'v>(
    t: &TableSpec,
    key_fields: &[String],
    at: usize,
    item: &'v Value,
    floats: FloatPolicy,
) -> Result<(Key, Cow<'v, Value>)> {
    if key_fields.is_empty() {
        let i = i64::try_from(at).map_err(|_| PatchErrorKind::OutOfRange)?;
        if i > t.key.0[0].max_int() {
            return Err(PatchErrorKind::OutOfRange.into());
        }
        return Ok((Key::int(i), Cow::Borrowed(item)));
    }
    let obj = item
        .as_object()
        .ok_or(PatchErrorKind::WrongType(Expected::Object))?;
    let mut atoms = Vec::with_capacity(key_fields.len());
    for (field, atom_ty) in key_fields.iter().zip(&t.key.0) {
        let v = obj
            .get(field)
            .ok_or_else(|| PatchErrorKind::MissingField(field.clone()))?;
        let atom = AtomTy::parse_atom_value(atom_ty, v, floats)
            .map_err(|e| PatchError::new(e).at(Seg::Field(field.clone())))?;
        atoms.push(atom);
    }
    let mut rest = obj.clone();
    for field in key_fields {
        rest.remove(field);
    }
    Ok((Key(atoms), Cow::Owned(Value::Object(rest))))
}

/// Decodes one table wire value; `home` tags records with their merged-directory file.
pub(crate) fn decode_table(
    t: &TableSpec,
    v: &Value,
    cx: &Cx<'_>,
    home: Option<&str>,
) -> Result<Table> {
    let mut table = Table::new(t.ordered());
    // `at` is where the row sits on the wire (an array index or the member
    // its key names), so an error maps back to the bytes that hold it.
    let put = |table: &mut Table, key: Key, raw: &Value, at: Seg| -> Result<()> {
        let row_ty = t
            .row_ty(&key)
            .ok_or_else(|| PatchError::new(PatchErrorKind::NoSuchSlot).at(at.clone()))?;
        let node = decode(row_ty, raw, cx).map_err(|e| e.at(at.clone()))?;
        if table.rows.contains_key(&key) {
            return Err(PatchError::new(PatchErrorKind::DuplicateKey).at(at));
        }
        table.push_base(key, node, home);
        Ok(())
    };
    match &t.encoding {
        Encoding::KeyedArray { key_fields, .. } => {
            let arr = v
                .as_array()
                .ok_or(PatchErrorKind::WrongType(Expected::Array))?;
            for (i, item) in arr.iter().enumerate() {
                let (key, raw) = record_key(t, key_fields, i, item, cx.floats)
                    .map_err(|e| e.at(Seg::Index(i)))?;
                if t.dense() && key.as_int() != i64::try_from(i).ok() {
                    return Err(PatchError::new(PatchErrorKind::DenseKeyMismatch).at(Seg::Index(i)));
                }
                put(&mut table, key, &raw, Seg::Index(i))?;
            }
        }
        Encoding::MapObject => {
            let obj = v
                .as_object()
                .ok_or(PatchErrorKind::WrongType(Expected::Object))?;
            for (name, raw) in obj {
                let key = t
                    .key
                    .parse_name(name)
                    .map_err(|e| PatchError::new(e).at(Seg::Field(name.clone())))?;
                put(&mut table, key.clone(), raw, Seg::Key(key))?;
            }
        }
    }
    Ok(table)
}

/// Decodes a merged directory (`file name -> map-object table`) into one table.
///
/// # Errors
///
/// A malformed file, or a key defined by two files.
pub fn decode_dir(t: &TableSpec, files: &BTreeMap<String, Value>, cx: &Cx<'_>) -> Result<Node> {
    let mut table = Table::new(false);
    for (file, v) in files {
        table.add_file(file);
        let part = decode_table(t, v, cx, Some(file)).map_err(|e| e.at(Seg::File(file.clone())))?;
        for (key, row) in part.rows {
            if table.rows.contains_key(&key) {
                return Err(
                    PatchError::new(PatchErrorKind::DuplicateKeyAcrossFiles(file.clone()))
                        .at(Seg::Key(key)),
                );
            }
            table.push_base(key, row, Some(file));
        }
    }
    Ok(Node::Table(table))
}

/// Encodes a canonical node as `ty`.
///
/// A node that does not fit its type is a broken engine invariant; it encodes
/// as `null` so fuzzing reports it through the round-trip laws.
#[must_use]
pub fn encode(ty: &Ty, n: &Node) -> Value {
    match (ty, n) {
        (Ty::Nullable(inner), node) => match node {
            Node::Prim(Value::Null) => Value::Null,
            other => encode(inner, other),
        },
        (_, Node::Prim(v) | Node::Any(v)) => v.clone(),
        (Ty::Struct(st), Node::Struct(m)) => Value::Object(
            m.iter()
                .map(|(k, c)| match st.fields.get(k) {
                    Some(f) => (k.clone(), encode(&f.ty, c)),
                    None => (k.clone(), encode(&Ty::Any, c)),
                })
                .collect(),
        ),
        (Ty::Union(u), Node::Struct(m)) => Value::Object(
            m.iter()
                .map(|(k, c)| match u.field(k) {
                    Some(f) => (k.clone(), encode(&f.ty, c)),
                    None => (k.clone(), encode(&Ty::Any, c)),
                })
                .collect(),
        ),
        (Ty::List { item, .. }, Node::List(items)) => {
            Value::Array(items.iter().map(|x| encode(item, x)).collect())
        }
        (Ty::Set(_), Node::Set(atoms)) => Value::Array(atoms.iter().map(Atom::to_json).collect()),
        (Ty::Grid { .. }, Node::Grid(rows)) => {
            Value::Array(rows.iter().map(|r| Value::Array(r.clone())).collect())
        }
        (Ty::Table(t), Node::Table(table)) => encode_table(t, table),
        _ => Value::Null,
    }
}

pub(crate) fn encode_table(t: &TableSpec, table: &Table) -> Value {
    let row = |key: &Key| {
        let node = &table.rows[key];
        t.row_ty(key).map_or(Value::Null, |ty| encode(ty, node))
    };
    match &t.encoding {
        Encoding::KeyedArray { key_fields, .. } => Value::Array(
            table
                .order()
                .map(|key| {
                    let mut v = row(key);
                    if let Value::Object(obj) = &mut v {
                        for (field, atom) in key_fields.iter().zip(&key.0) {
                            obj.insert(field.clone(), atom.to_json());
                        }
                    }
                    v
                })
                .collect(),
        ),
        Encoding::MapObject => Value::Object(table.order().map(|k| (k.name(), row(k))).collect()),
    }
}

/// Encodes a merged-directory table back into its files.
#[must_use]
pub fn encode_dir(t: &TableSpec, table: &Table) -> BTreeMap<String, Value> {
    let mut out: BTreeMap<String, Map<String, Value>> = table
        .files()
        .iter()
        .map(|f| (f.clone(), Map::new()))
        .collect();
    for (key, node) in &table.rows {
        let file = table.home(key).unwrap_or_default().to_owned();
        let v = t.row_ty(key).map_or(Value::Null, |ty| encode(ty, node));
        out.entry(file).or_default().insert(key.name(), v);
    }
    out.into_iter()
        .map(|(f, m)| (f, Value::Object(m)))
        .collect()
}
