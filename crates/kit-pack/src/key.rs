//! Record keys: typed and ordered, with exactly one spelling as a JSON
//! property name and one as a JSON value.
//!
//! Integer atoms are `0` or digits without a leading zero, below
//! `10^digits`. String atoms are `[a-z0-9_][a-z0-9_.]*`. Text atoms are any
//! printable ASCII (`0x20..=0x7E`) not starting with `$`, for tables keyed by
//! names, paths or single glyphs; they stand alone, never in a composite
//! key. Composite keys join atoms with `:` in property names (no atom they
//! admit can contain `:`) and are arrays as values. No key can start with
//! `$`, which is reserved for directives.

use crate::error::{Expected, PatchErrorKind};
use crate::num::{FloatPolicy, read_int};
use serde_json::{Value, json};
use std::fmt;

/// One key component, or one primitive set element.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Atom {
    /// An integer.
    Int(i64),
    /// A string.
    Str(String),
}

impl Atom {
    /// The JSON value spelling.
    #[must_use]
    pub fn to_json(&self) -> Value {
        match self {
            Self::Int(i) => Value::from(*i),
            Self::Str(s) => Value::String(s.clone()),
        }
    }
}

impl fmt::Display for Atom {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Int(i) => write!(f, "{i}"),
            Self::Str(s) => f.write_str(s),
        }
    }
}

/// Grammar of one key component.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub enum AtomTy {
    /// Non-negative integer below `10^digits` (`digits` in `1..=15`).
    Int {
        /// Maximum digit count.
        digits: u8,
    },
    /// Identifier-like string of at most `max_len` bytes.
    Str {
        /// Maximum length.
        max_len: u8,
    },
    /// Printable ASCII string of `1..=max_len` bytes, not starting with
    /// `$`; only as a table's single key atom.
    Text {
        /// Maximum length.
        max_len: u8,
    },
}

fn is_head(c: u8) -> bool {
    c.is_ascii_lowercase() || c.is_ascii_digit() || c == b'_'
}

impl AtomTy {
    /// Largest integer this atom admits.
    #[must_use]
    pub fn max_int(&self) -> i64 {
        match self {
            Self::Int { digits } => 10_i64.pow(u32::from(*digits)) - 1,
            Self::Str { .. } | Self::Text { .. } => 0,
        }
    }

    /// Whether a string is a valid string atom.
    #[must_use]
    pub fn str_ok(s: &str, max_len: u8) -> bool {
        let b = s.as_bytes();
        !b.is_empty()
            && b.len() <= usize::from(max_len)
            && is_head(b[0])
            && b[1..].iter().all(|&c| is_head(c) || c == b'.')
    }

    /// Whether a string is a valid text atom.
    #[must_use]
    pub fn text_ok(s: &str, max_len: u8) -> bool {
        let b = s.as_bytes();
        !b.is_empty()
            && b.len() <= usize::from(max_len)
            && b[0] != b'$'
            && b.iter().all(|c| (0x20..=0x7E).contains(c))
    }

    /// Whether `s` is in this string grammar (never for integers).
    fn str_in(&self, s: &str) -> bool {
        match self {
            Self::Int { .. } => false,
            Self::Str { max_len } => Self::str_ok(s, *max_len),
            Self::Text { max_len } => Self::text_ok(s, *max_len),
        }
    }

    fn parse_name(&self, s: &str) -> Option<Atom> {
        match self {
            Self::Int { digits } => {
                let b = s.as_bytes();
                if b.is_empty()
                    || b.len() > usize::from(*digits)
                    || !b.iter().all(u8::is_ascii_digit)
                    || (b.len() > 1 && b[0] == b'0')
                {
                    return None;
                }
                s.parse::<i64>().ok().map(Atom::Int)
            }
            Self::Str { .. } | Self::Text { .. } => self.str_in(s).then(|| Atom::Str(s.to_owned())),
        }
    }

    pub(crate) fn parse_atom_value(
        &self,
        v: &Value,
        floats: FloatPolicy,
    ) -> Result<Atom, PatchErrorKind> {
        match self {
            Self::Int { .. } => read_int(v, 0, self.max_int(), floats).map(Atom::Int),
            Self::Str { .. } | Self::Text { .. } => match v {
                Value::String(s) if self.str_in(s) => Ok(Atom::Str(s.clone())),
                Value::String(s) => Err(PatchErrorKind::InvalidKey(s.clone())),
                _ => Err(PatchErrorKind::WrongType(Expected::String)),
            },
        }
    }

    fn name_regex(&self) -> String {
        match self {
            Self::Int { digits } => format!("(0|[1-9][0-9]{{0,{}}})", digits - 1),
            Self::Str { max_len } => format!("[a-z0-9_][a-z0-9_.]{{0,{}}}", max_len - 1),
            // Printable ASCII, the first character anything but `$`.
            Self::Text { max_len: 1 } => r"[\x20-\x23\x25-\x7e]".to_owned(),
            Self::Text { max_len } => {
                format!(r"[\x20-\x23\x25-\x7e][\x20-\x7e]{{0,{}}}", max_len - 1)
            }
        }
    }

    fn value_schema(&self) -> Value {
        match self {
            Self::Int { .. } => json!({"type": "integer", "minimum": 0, "maximum": self.max_int()}),
            Self::Str { .. } | Self::Text { .. } => {
                json!({"type": "string", "pattern": format!("^{}$", self.name_regex())})
            }
        }
    }

    /// Whether `atom` is in this grammar's domain.
    #[must_use]
    pub fn admits(&self, atom: &Atom) -> bool {
        match (self, atom) {
            (Self::Int { .. }, Atom::Int(i)) => (0..=self.max_int()).contains(i),
            (Self::Str { .. } | Self::Text { .. }, Atom::Str(s)) => self.str_in(s),
            _ => false,
        }
    }
}

/// A record key: one atom, or several for a composite key.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Key(pub Vec<Atom>);

impl Key {
    /// A single integer key.
    #[must_use]
    pub fn int(i: i64) -> Self {
        Self(vec![Atom::Int(i)])
    }

    /// A single string key.
    #[must_use]
    pub fn str(s: &str) -> Self {
        Self(vec![Atom::Str(s.to_owned())])
    }

    /// The integer of a single integer key.
    #[must_use]
    pub fn as_int(&self) -> Option<i64> {
        match self.0.as_slice() {
            [Atom::Int(i)] => Some(*i),
            _ => None,
        }
    }

    /// The property-name spelling.
    #[must_use]
    pub fn name(&self) -> String {
        let parts: Vec<String> = self.0.iter().map(ToString::to_string).collect();
        parts.join(":")
    }

    /// The JSON value spelling.
    #[must_use]
    pub fn to_json(&self) -> Value {
        match self.0.as_slice() {
            [one] => one.to_json(),
            many => Value::Array(many.iter().map(Atom::to_json).collect()),
        }
    }
}

impl fmt::Display for Key {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.name())
    }
}

/// Grammar of a table's keys.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct KeyTy(pub Vec<AtomTy>);

impl KeyTy {
    /// Single integer keys of at most `digits` digits.
    #[must_use]
    pub fn int(digits: u8) -> Self {
        Self(vec![AtomTy::Int { digits }])
    }

    /// Single string keys of at most `max_len` bytes.
    #[must_use]
    pub fn str(max_len: u8) -> Self {
        Self(vec![AtomTy::Str { max_len }])
    }

    /// Single printable-ASCII text keys of at most `max_len` bytes
    /// ([`AtomTy::Text`]).
    #[must_use]
    pub fn text(max_len: u8) -> Self {
        Self(vec![AtomTy::Text { max_len }])
    }

    /// Parses a property-name spelling.
    ///
    /// # Errors
    ///
    /// [`PatchErrorKind::InvalidKey`] when the name is outside the grammar.
    pub fn parse_name(&self, s: &str) -> Result<Key, PatchErrorKind> {
        // A single atom is the whole name: only composite keys split on
        // `:`, which a text atom may hold.
        if let [one] = self.0.as_slice() {
            return one
                .parse_name(s)
                .map(|a| Key(vec![a]))
                .ok_or_else(|| PatchErrorKind::InvalidKey(s.to_owned()));
        }
        let parts: Vec<&str> = s.split(':').collect();
        if parts.len() != self.0.len() {
            return Err(PatchErrorKind::InvalidKey(s.to_owned()));
        }
        parts
            .iter()
            .zip(&self.0)
            .map(|(p, a)| {
                a.parse_name(p)
                    .ok_or_else(|| PatchErrorKind::InvalidKey(s.to_owned()))
            })
            .collect::<Result<Vec<_>, _>>()
            .map(Key)
    }

    /// Parses a JSON value spelling.
    ///
    /// # Errors
    ///
    /// Wrong type, wrong arity, or an atom outside the grammar.
    pub fn parse_value(&self, v: &Value, floats: FloatPolicy) -> Result<Key, PatchErrorKind> {
        if let [one] = self.0.as_slice() {
            return one.parse_atom_value(v, floats).map(|a| Key(vec![a]));
        }
        let Value::Array(items) = v else {
            return Err(PatchErrorKind::WrongType(Expected::Array));
        };
        if items.len() != self.0.len() {
            return Err(PatchErrorKind::InvalidKey(v.to_string()));
        }
        items
            .iter()
            .zip(&self.0)
            .map(|(item, a)| a.parse_atom_value(item, floats))
            .collect::<Result<Vec<_>, _>>()
            .map(Key)
    }

    /// Anchored ECMA-262 pattern matching exactly the property-name spellings.
    #[must_use]
    pub fn name_pattern(&self) -> String {
        let parts: Vec<String> = self.0.iter().map(AtomTy::name_regex).collect();
        format!("^{}$", parts.join(":"))
    }

    /// Draft 2020-12 schema matching exactly the JSON value spellings
    /// (modulo the integral-float gap under integer-strict policy).
    #[must_use]
    pub fn value_schema(&self) -> Value {
        if let [one] = self.0.as_slice() {
            return one.value_schema();
        }
        let items: Vec<Value> = self.0.iter().map(AtomTy::value_schema).collect();
        json!({"type": "array", "prefixItems": items, "minItems": self.0.len(), "maxItems": self.0.len()})
    }

    /// Whether `key` is in this grammar's domain.
    #[must_use]
    pub fn admits(&self, key: &Key) -> bool {
        key.0.len() == self.0.len() && key.0.iter().zip(&self.0).all(|(a, t)| t.admits(a))
    }
}
