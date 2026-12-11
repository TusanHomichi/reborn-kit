//! Deterministic generators for property tests, differential tests and the
//! benchmark: valid values of any spec type, and spec-legal mutations.
//!
//! Property tests feed these from `proptest` seeds, so a failing case
//! reproduces from its seed.

use crate::key::{Atom, AtomTy, Key, KeyTy};
use crate::node::{Node, Table};
use crate::num::{FloatPolicy, FloatWidth, canon_float, float_value};
use crate::ty::{Charset, Rows, StructTy, TableSpec, Ty};
use serde_json::{Map, Value};
use std::collections::{BTreeMap, BTreeSet};

/// SplitMix64.
#[derive(Debug, Clone)]
pub struct Rng(u64);

impl Rng {
    /// A generator for `seed`.
    #[must_use]
    pub fn new(seed: u64) -> Self {
        Self(seed ^ 0x9E37_79B9_7F4A_7C15)
    }

    /// Next 64 random bits.
    pub fn next_u64(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }

    /// Uniform in `0..n` (`0` when `n == 0`).
    pub fn below(&mut self, n: u64) -> u64 {
        if n == 0 { 0 } else { self.next_u64() % n }
    }

    /// True with probability `percent`/100.
    pub fn chance(&mut self, percent: u64) -> bool {
        self.below(100) < percent
    }

    /// A uniform index into a non-empty slice length.
    pub fn index(&mut self, len: usize) -> usize {
        usize::try_from(self.below(len as u64)).unwrap_or(0)
    }
}

/// Value generator for one document.
pub struct Gen<'a> {
    /// Randomness.
    pub rng: Rng,
    /// Number policy of the document.
    pub floats: FloatPolicy,
    /// Capabilities patches will hold (mutations never touch other fields).
    pub caps: &'a BTreeSet<String>,
}

const CHARS: &[char] = &['a', 'b', 'z', '_', '.', ' ', '9', 'é', '漢'];
const KEY_HEAD: &[u8] = b"abc0_";
const KEY_TAIL: &[u8] = b"abc0_.";
/// Text key bytes: case, path and pointer-escape characters, `:`, a space
/// and punctuation; a later byte may also be `$`.
const TEXT_HEAD: &[u8] = b"aZ0/~: !-'.";
const TEXT_TAIL: &[u8] = b"aZ0/~: !-'.$";

impl Gen<'_> {
    fn int(&mut self, min: i64, max: i64) -> i64 {
        let span = |r: &mut Rng, lo: i64, hi: i64| {
            let width = u64::try_from(hi - lo).unwrap_or(u64::MAX).saturating_add(1);
            lo + i64::try_from(r.below(width)).unwrap_or(0)
        };
        match self.rng.below(10) {
            0 => min,
            1 => max,
            2 | 3 => span(&mut self.rng, min, max),
            _ => span(&mut self.rng, min.max(-5), max.min(40).max(min.max(-5))),
        }
    }

    fn float(&mut self, min: f64, max: f64) -> f64 {
        let width = match self.floats {
            FloatPolicy::Allow { width } => width,
            FloatPolicy::Disallow => FloatWidth::F64,
        };
        #[allow(clippy::cast_precision_loss)]
        let raw = match self.rng.below(6) {
            0 => 0.1,
            1 => -2.5,
            2 => 1.0 / 3.0,
            3 => 1e10,
            _ => (self.rng.below(1_000_000) as f64 - 500_000.0) / 977.0,
        };
        canon_float(raw.clamp(min, max), width)
    }

    /// A short string of `charset`'s characters (else of [`CHARS`]).
    fn string(&mut self, max_chars: u32, charset: Option<&Charset>) -> String {
        let len = self.rng.below(u64::from(max_chars.min(6)) + 1);
        (0..len)
            .map(|_| match charset.map(Charset::as_ranges) {
                Some(ranges) if !ranges.is_empty() => {
                    let (lo, hi) = ranges[self.rng.index(ranges.len())];
                    let span = u64::from(u32::from(hi) - u32::from(lo)) + 1;
                    // The surrogate gap inside a range has no characters.
                    u32::try_from(self.rng.below(span))
                        .ok()
                        .and_then(|off| char::from_u32(u32::from(lo) + off))
                        .unwrap_or(lo)
                }
                _ => CHARS[self.rng.index(CHARS.len())],
            })
            .collect()
    }

    fn atom(&mut self, ty: &AtomTy) -> Atom {
        match ty {
            AtomTy::Int { .. } => Atom::Int(
                i64::try_from(self.rng.below(24))
                    .unwrap_or(0)
                    .min(ty.max_int()),
            ),
            AtomTy::Str { max_len } => {
                let len = 1 + self.rng.below(u64::from((*max_len).min(4)));
                let mut s = String::new();
                for i in 0..len {
                    let set = if i == 0 { KEY_HEAD } else { KEY_TAIL };
                    s.push(char::from(set[self.rng.index(set.len())]));
                }
                Atom::Str(s)
            }
            AtomTy::Text { max_len } => {
                let len = 1 + self.rng.below(u64::from((*max_len).min(5)));
                let s: String = (0..len)
                    .map(|i| {
                        let set = if i == 0 { TEXT_HEAD } else { TEXT_TAIL };
                        char::from(set[self.rng.index(set.len())])
                    })
                    .collect();
                Atom::Str(s)
            }
        }
    }

    /// A random key of grammar `kt`.
    pub fn key(&mut self, kt: &KeyTy) -> Key {
        Key(kt.0.iter().map(|a| self.atom(a)).collect())
    }

    /// A random valid value of `ty`, including non-writable fields (base data).
    pub fn node(&mut self, ty: &Ty) -> Node {
        self.value(ty, false)
    }

    /// A random valid value a patch may write (no non-writable fields).
    pub fn patch_value(&mut self, ty: &Ty) -> Node {
        self.value(ty, true)
    }

    fn value(&mut self, ty: &Ty, patch: bool) -> Node {
        match ty {
            Ty::Bool => Node::Prim(Value::Bool(self.rng.chance(50))),
            Ty::Int { min, max } => Node::Prim(Value::from(self.int(*min, *max))),
            Ty::Float { min, max } => Node::Prim(float_value(self.float(*min, *max))),
            Ty::Str { max_chars, charset } => {
                Node::Prim(Value::String(self.string(*max_chars, charset.as_ref())))
            }
            Ty::Enum(vs) => Node::Prim(Value::String(vs[self.rng.index(vs.len())].clone())),
            Ty::Ladder(steps) => Node::Prim(Value::from(steps[self.rng.index(steps.len())])),
            Ty::Ref { key, .. } => Node::Prim(self.key(key).to_json()),
            Ty::Nullable(inner) => {
                if self.rng.chance(25) {
                    Node::Prim(Value::Null)
                } else {
                    self.value(inner, patch)
                }
            }
            Ty::Struct(st) => Node::Struct(self.fields(st, patch)),
            Ty::Union(u) => {
                let names: Vec<&String> = u.variants.keys().collect();
                let name = names[self.rng.index(names.len())];
                let mut fields = self.fields(&u.variants[name], patch);
                fields.insert(
                    u.kind_field.clone(),
                    Node::Prim(Value::String(name.clone())),
                );
                Node::Struct(fields)
            }
            Ty::List { item, max_items } => {
                let n = self.rng.below(u64::from((*max_items).min(3)) + 1);
                Node::List((0..n).map(|_| self.value(item, patch)).collect())
            }
            Ty::Set(item) => {
                let n = self.rng.below(5);
                Node::Set(
                    (0..n)
                        .filter_map(|_| atom_of(&self.value(item, patch)))
                        .collect(),
                )
            }
            Ty::Grid { cell, max_dim } => {
                let rows = 1 + self.rng.below(u64::from((*max_dim).min(3)));
                let cols = 1 + self.rng.below(u64::from((*max_dim).min(4)));
                Node::Grid(
                    (0..rows)
                        .map(|_| {
                            (0..cols)
                                .filter_map(|_| prim(self.value(cell, patch)))
                                .collect()
                        })
                        .collect(),
                )
            }
            Ty::Table(t) => Node::Table(self.table(t, patch, &[])),
            Ty::Any => Node::Any(self.any(2)),
        }
    }

    fn fields(&mut self, st: &StructTy, patch: bool) -> BTreeMap<String, Node> {
        let mut out = BTreeMap::new();
        for (name, f) in &st.fields {
            if patch && !f.writable(self.caps) {
                continue;
            }
            if f.required || self.rng.chance(50) {
                out.insert(name.clone(), self.value(&f.ty, patch));
            }
        }
        out
    }

    fn any(&mut self, depth: u32) -> Value {
        match self.rng.below(if depth == 0 { 3 } else { 5 }) {
            0 => Value::from(self.int(-3, 99)),
            1 => Value::String(self.string(4, None)),
            2 => Value::Bool(self.rng.chance(50)),
            3 => Value::Array(
                (0..self.rng.below(3))
                    .map(|_| self.any(depth - 1))
                    .collect(),
            ),
            _ => {
                let mut m = Map::new();
                for _ in 0..self.rng.below(3) {
                    let k = self.string(3, None).replace('$', "_");
                    m.insert(k, self.any(depth - 1));
                }
                Value::Object(m)
            }
        }
    }

    /// A random table; `files` gives merged-directory homes.
    pub fn table(&mut self, t: &TableSpec, patch: bool, files: &[&str]) -> Table {
        let mut table = Table::new(t.ordered());
        for f in files {
            table.add_file(f);
        }
        let keys: Vec<Key> = match &t.rows {
            Rows::BySlot(classes) => {
                let last = classes.iter().map(|c| c.last).max().unwrap_or(-1);
                (0..=last).map(Key::int).collect()
            }
            Rows::Uniform(_) if t.dense() => (0..i64::try_from(self.rng.below(5)).unwrap_or(0))
                .map(Key::int)
                .collect(),
            Rows::Uniform(_) => {
                let mut seen = BTreeSet::new();
                let mut keys = Vec::new();
                for _ in 0..self.rng.below(7) {
                    let k = self.key(&t.key);
                    if seen.insert(k.clone()) {
                        keys.push(k);
                    }
                }
                keys
            }
        };
        for key in keys {
            let Some(row_ty) = t.row_ty(&key) else {
                continue;
            };
            let row = self.value(row_ty, patch);
            let home = (!files.is_empty()).then(|| files[self.rng.index(files.len())]);
            table.push_base(key, row, home);
        }
        table
    }

    /// A spec-legal mutation of `n`: every change is one a patch can express
    /// (non-writable fields keep their values, dense tables change only at
    /// the tail, merged-directory records keep their files).
    pub fn mutate(&mut self, ty: &Ty, n: &Node) -> Node {
        match (ty, n) {
            (Ty::Nullable(inner), Node::Prim(Value::Null)) => {
                if self.rng.chance(20) {
                    self.patch_value(inner)
                } else {
                    n.clone()
                }
            }
            (Ty::Nullable(inner), _) => {
                if self.rng.chance(15) {
                    Node::Prim(Value::Null)
                } else {
                    self.mutate(inner, n)
                }
            }
            (Ty::Struct(st), Node::Struct(m)) => Node::Struct(self.mutate_fields(st, m)),
            (Ty::Union(u), Node::Struct(m)) => {
                let tag = match m.get(&u.kind_field) {
                    Some(Node::Prim(Value::String(s))) => s.clone(),
                    _ => return n.clone(),
                };
                if u.variants.len() > 1 && self.rng.chance(20) {
                    let others: Vec<&String> = u.variants.keys().filter(|k| **k != tag).collect();
                    let name = others[self.rng.index(others.len())];
                    let mut fields = self.fields(&u.variants[name], true);
                    fields.insert(
                        u.kind_field.clone(),
                        Node::Prim(Value::String(name.clone())),
                    );
                    return Node::Struct(fields);
                }
                let mut fields =
                    self.mutate_fields(&u.variants[&tag], &strip_tag(m, &u.kind_field));
                fields.insert(u.kind_field.clone(), Node::Prim(Value::String(tag)));
                Node::Struct(fields)
            }
            (Ty::Set(item), Node::Set(set)) => {
                let mut set = set.clone();
                for _ in 0..self.rng.below(3) {
                    if !set.is_empty() && self.rng.chance(50) {
                        let victim = set.iter().nth(self.rng.index(set.len())).cloned();
                        if let Some(v) = victim {
                            set.remove(&v);
                        }
                    } else if let Some(a) = atom_of(&self.patch_value(item)) {
                        set.insert(a);
                    }
                }
                Node::Set(set)
            }
            (Ty::Grid { cell, .. }, Node::Grid(rows)) => {
                let mut rows = rows.clone();
                for _ in 0..self.rng.below(4) {
                    let r = self.rng.index(rows.len());
                    if rows[r].is_empty() {
                        continue;
                    }
                    let c = self.rng.index(rows[r].len());
                    if let Some(v) = prim(self.patch_value(cell)) {
                        rows[r][c] = v;
                    }
                }
                Node::Grid(rows)
            }
            (Ty::Table(t), Node::Table(table)) => Node::Table(self.mutate_table(t, table)),
            (Ty::Any, _) | (Ty::List { .. }, _) => {
                if self.rng.chance(25) {
                    self.patch_value(ty)
                } else {
                    n.clone()
                }
            }
            _ => {
                if self.rng.chance(30) {
                    self.patch_value(ty)
                } else {
                    n.clone()
                }
            }
        }
    }

    fn mutate_fields(
        &mut self,
        st: &StructTy,
        m: &BTreeMap<String, Node>,
    ) -> BTreeMap<String, Node> {
        let mut out = m.clone();
        for (name, f) in &st.fields {
            if !f.writable(self.caps) {
                continue;
            }
            match m.get(name) {
                Some(_) if !f.required && self.rng.chance(12) => {
                    out.remove(name);
                }
                Some(child) => {
                    let next = self.mutate(&f.ty, child);
                    out.insert(name.clone(), next);
                }
                None if self.rng.chance(15) => {
                    let fresh = self.patch_value(&f.ty);
                    out.insert(name.clone(), fresh);
                }
                None => {}
            }
        }
        out
    }

    /// A spec-legal mutation of a table.
    pub fn mutate_table(&mut self, t: &TableSpec, table: &Table) -> Table {
        let mut out = table.clone();
        let keys: Vec<Key> = table.rows.keys().cloned().collect();
        for key in &keys {
            if self.rng.chance(35)
                && let Some(row_ty) = t.row_ty(key)
            {
                let next = self.mutate(row_ty, &table.rows[key]);
                out.rows.insert(key.clone(), next);
            }
        }
        if t.delete {
            if t.dense() {
                for _ in 0..self.rng.below(3) {
                    if let Some(last) = out.rows.keys().next_back().cloned() {
                        out.remove(&last);
                    }
                }
            } else {
                for key in &keys {
                    if self.rng.chance(12) {
                        out.remove(key);
                    }
                }
            }
        }
        let files: Vec<String> = out.files().iter().cloned().collect();
        if t.add {
            for _ in 0..self.rng.below(3) {
                let key = if t.dense() {
                    Key::int(i64::try_from(out.rows.len()).unwrap_or(0))
                } else {
                    self.key(&t.key)
                };
                // Re-adding a deleted base key would move it in a stable
                // order or to another file; a patch expresses that as an edit.
                let reused = !t.dense() && table.rows.contains_key(&key);
                if out.rows.contains_key(&key) || reused || !t.key.admits(&key) {
                    continue;
                }
                let Some(row_ty) = t.row_ty(&key) else {
                    continue;
                };
                let row = self.patch_value(row_ty);
                let home = (!files.is_empty()).then(|| files[self.rng.index(files.len())].as_str());
                out.insert_added(key, row, home);
            }
        }
        if t.ordered() && self.rng.chance(6) {
            out = self.reorder(&out);
        }
        out
    }

    /// The same records in a shuffled base order, which only a whole
    /// `$replace` can express.
    fn reorder(&mut self, table: &Table) -> Table {
        let mut keys: Vec<Key> = table.order().cloned().collect();
        for i in (1..keys.len()).rev() {
            keys.swap(i, self.rng.index(i + 1));
        }
        let mut out = Table::new(true);
        for key in keys {
            out.push_base(key.clone(), table.rows[&key].clone(), None);
        }
        out
    }
}

fn strip_tag(m: &BTreeMap<String, Node>, tag: &str) -> BTreeMap<String, Node> {
    let mut m = m.clone();
    m.remove(tag);
    m
}

fn prim(n: Node) -> Option<Value> {
    match n {
        Node::Prim(v) => Some(v),
        _ => None,
    }
}

/// The set element a primitive node holds.
#[must_use]
pub fn atom_of(n: &Node) -> Option<Atom> {
    match n {
        Node::Prim(Value::Number(x)) => x.as_i64().map(Atom::Int),
        Node::Prim(Value::String(s)) => Some(Atom::Str(s.clone())),
        _ => None,
    }
}
