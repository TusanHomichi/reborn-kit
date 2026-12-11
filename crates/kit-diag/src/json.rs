//! Spanned JSON values: every node remembers the file and byte span it came
//! from, so an error found anywhere later (a decode, a patch rule, a
//! post-merge check) resolves to the exact token through a [`JsonPointer`].
//! Nothing in the kit searches file text for a key.

use crate::pointer::JsonPointer;
use serde_json::{Map, Number, Value};

/// Index of a registered file inside a [`crate::SourceMap`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct FileId(pub(crate) u32);

impl FileId {
    /// Origin for values the kit or a codec synthesizes without a file.
    pub const SYNTHETIC: Self = Self(u32::MAX);

    /// Whether this id names a real parsed file.
    #[must_use]
    pub fn is_synthetic(self) -> bool {
        self == Self::SYNTHETIC
    }
}

/// Half-open byte range `start..end` inside one file's text.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Default)]
pub struct Span {
    /// First byte of the token.
    pub start: usize,
    /// One past the last byte of the token.
    pub end: usize,
}

impl Span {
    /// The span `start..end`.
    #[must_use]
    pub const fn new(start: usize, end: usize) -> Self {
        Self { start, end }
    }
}

/// Where a node came from: the file and the token's byte span.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Origin {
    /// File holding the token.
    pub file: FileId,
    /// Byte span of the token.
    pub span: Span,
}

impl Origin {
    /// An origin with no file (values synthesized by the kit or a codec).
    pub const SYNTHETIC: Self = Self {
        file: FileId::SYNTHETIC,
        span: Span { start: 0, end: 0 },
    };
}

/// One object member, with the origin of its key token.
#[derive(Debug, Clone, PartialEq)]
pub struct Member {
    /// Member name.
    pub key: String,
    /// Origin of the quoted key token.
    pub key_origin: Origin,
    /// Member value.
    pub value: JsonNode,
}

/// JSON value kinds.
#[derive(Debug, Clone, PartialEq)]
pub enum JsonKind {
    /// `null`
    Null,
    /// `true` / `false`
    Bool(bool),
    /// Integer tokens stay exact (`u64`/`i64`); only fractional or exponent
    /// tokens become `f64`.
    Number(Number),
    /// String with escapes decoded.
    String(String),
    /// Array elements in order.
    Array(Vec<JsonNode>),
    /// Object members in source order; duplicate keys are a syntax error.
    Object(Vec<Member>),
}

/// A JSON value plus the origin of the token that produced it.
#[derive(Debug, Clone, PartialEq)]
pub struct JsonNode {
    /// File and span of the value token.
    pub origin: Origin,
    /// The value.
    pub kind: JsonKind,
}

impl JsonNode {
    /// Builds a node.
    #[must_use]
    pub const fn new(origin: Origin, kind: JsonKind) -> Self {
        Self { origin, kind }
    }

    /// The members of an object node.
    #[must_use]
    pub fn as_object(&self) -> Option<&[Member]> {
        match &self.kind {
            JsonKind::Object(members) => Some(members),
            _ => None,
        }
    }

    /// The elements of an array node.
    #[must_use]
    pub fn as_array(&self) -> Option<&[JsonNode]> {
        match &self.kind {
            JsonKind::Array(items) => Some(items),
            _ => None,
        }
    }

    /// The text of a string node.
    #[must_use]
    pub fn as_str(&self) -> Option<&str> {
        match &self.kind {
            JsonKind::String(text) => Some(text),
            _ => None,
        }
    }

    /// The member named `key` of an object node.
    #[must_use]
    pub fn member(&self, key: &str) -> Option<&Member> {
        self.as_object()?.iter().find(|m| m.key == key)
    }

    /// The value of member `key` of an object node.
    #[must_use]
    pub fn get(&self, key: &str) -> Option<&JsonNode> {
        self.member(key).map(|m| &m.value)
    }

    /// Follows `pointer` from this node (object keys and array indices).
    #[must_use]
    pub fn pointer(&self, pointer: &JsonPointer) -> Option<&JsonNode> {
        let mut current = self;
        for token in pointer.tokens() {
            current = match &current.kind {
                JsonKind::Object(members) => &members.iter().find(|m| m.key == *token)?.value,
                JsonKind::Array(items) => items.get(token.parse::<usize>().ok()?)?,
                _ => return None,
            };
        }
        Some(current)
    }

    /// Short name of the value kind, for diagnostics.
    #[must_use]
    pub fn kind_name(&self) -> &'static str {
        match self.kind {
            JsonKind::Null => "null",
            JsonKind::Bool(_) => "boolean",
            JsonKind::Number(_) => "number",
            JsonKind::String(_) => "string",
            JsonKind::Array(_) => "array",
            JsonKind::Object(_) => "object",
        }
    }

    /// Converts to a plain [`serde_json::Value`] (origins dropped).
    #[must_use]
    pub fn to_value(&self) -> Value {
        match &self.kind {
            JsonKind::Null => Value::Null,
            JsonKind::Bool(b) => Value::Bool(*b),
            JsonKind::Number(n) => Value::Number(n.clone()),
            JsonKind::String(s) => Value::String(s.clone()),
            JsonKind::Array(items) => Value::Array(items.iter().map(Self::to_value).collect()),
            JsonKind::Object(members) => Value::Object(
                members
                    .iter()
                    .map(|m| (m.key.clone(), m.value.to_value()))
                    .collect::<Map<_, _>>(),
            ),
        }
    }

    /// Builds a node tree from `value`, stamping every node with `origin`.
    #[must_use]
    pub fn from_value(value: &Value, origin: Origin) -> Self {
        let kind = match value {
            Value::Null => JsonKind::Null,
            Value::Bool(b) => JsonKind::Bool(*b),
            Value::Number(n) => JsonKind::Number(n.clone()),
            Value::String(s) => JsonKind::String(s.clone()),
            Value::Array(items) => {
                JsonKind::Array(items.iter().map(|v| Self::from_value(v, origin)).collect())
            }
            Value::Object(map) => JsonKind::Object(
                map.iter()
                    .map(|(k, v)| Member {
                        key: k.clone(),
                        key_origin: origin,
                        value: Self::from_value(v, origin),
                    })
                    .collect(),
            ),
        };
        Self { origin, kind }
    }

    /// The deepest node on `pointer`'s path and how many tokens it matched,
    /// so a location that no longer exists (a key a patch deleted, a
    /// position past the end) still lands on its nearest written ancestor.
    #[must_use]
    pub fn locate(&self, pointer: &JsonPointer) -> (&Self, usize) {
        let mut current = self;
        for (depth, token) in pointer.tokens().iter().enumerate() {
            let next = match &current.kind {
                JsonKind::Object(members) => {
                    members.iter().find(|m| m.key == *token).map(|m| &m.value)
                }
                JsonKind::Array(items) => token.parse::<usize>().ok().and_then(|i| items.get(i)),
                _ => None,
            };
            match next {
                Some(node) => current = node,
                None => return (current, depth),
            }
        }
        (current, pointer.tokens().len())
    }
}

/// 1-based line and column (in characters) of byte `offset` in `text`.
#[must_use]
pub fn line_col(text: &str, offset: usize) -> (usize, usize) {
    let offset = offset.min(text.len());
    let before = &text[..text.floor_char_boundary(offset)];
    let line = before.matches('\n').count() + 1;
    let line_start = before.rfind('\n').map_or(0, |i| i + 1);
    let column = before[line_start..].chars().count() + 1;
    (line, column)
}
