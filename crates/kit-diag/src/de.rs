//! A serde [`Deserializer`](serde::Deserializer) over spanned [`JsonNode`] trees.
//!
//! Errors are typed ([`DecodeErrorKind`]) and carry the JSON pointer and the
//! origin of the offending token, so callers match variants, never messages.
//!
//! Decoding is strict by construction: serde asks a deserializer to skip an
//! unknown field through `deserialize_ignored_any`, and in
//! [`DecodeMode::Strict`] that call is an [`DecodeErrorKind::UnknownField`]
//! error. A consumer type therefore rejects unknown fields even if it forgot
//! `#[serde(deny_unknown_fields)]`. [`DecodeMode::Lenient`] (for legacy
//! settings files that were always lenient) records every skipped pointer
//! instead, so nothing is dropped silently.
//!
//! Named-field structs require JSON objects in both modes. Serde also
//! generates positional visitors for these types, which would otherwise
//! accept a value such as an empty array when all fields have defaults.
//! Tuple structs and ordinary arrays keep their sequence representation.
//!
//! Struct variants decode like structs: unknown fields inside an externally
//! tagged variant, or an adjacently tagged one whose tag comes first, fail
//! when strict and are reported when lenient.
//!
//! Limit: serde buffers `#[serde(untagged)]`, `#[serde(flatten)]`,
//! internally tagged enums and adjacently tagged content that precedes its
//! tag into its own private content type and replays them without this
//! deserializer, so strictness, lenient reports and spans stop at such a
//! field. Kit-facing record types must not use those shapes (see
//! `docs/DESIGN.md`, "Decoding and serde shapes").

use crate::json::{JsonKind, JsonNode, Member, Origin};
use crate::pointer::JsonPointer;
use serde::de::{
    self, DeserializeOwned, DeserializeSeed, EnumAccess, IntoDeserializer, MapAccess, SeqAccess,
    VariantAccess, Visitor,
};
use serde::forward_to_deserialize_any;
use std::cell::RefCell;
use std::fmt;

/// Whether unknown fields are an error or recorded and skipped.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DecodeMode {
    /// Unknown fields are [`DecodeErrorKind::UnknownField`] errors.
    Strict,
    /// Unknown fields are skipped and reported by pointer.
    Lenient,
}

/// Why a node does not decode as the requested type.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum DecodeErrorKind {
    /// A field the type does not declare.
    UnknownField {
        /// The field name.
        field: String,
        /// Declared fields, when serde reports them.
        expected: &'static [&'static str],
    },
    /// A required field is absent.
    MissingField {
        /// The field name.
        field: &'static str,
    },
    /// A field appears twice (only possible through aliases).
    DuplicateField {
        /// The field name.
        field: &'static str,
    },
    /// Wrong JSON kind (for example a string where a number belongs).
    InvalidType {
        /// What was found, as serde describes it.
        found: String,
        /// What the type expected.
        expected: String,
    },
    /// Right kind, unacceptable value (out of range, off a closed scale).
    InvalidValue {
        /// What was found, as serde describes it.
        found: String,
        /// What the type expected.
        expected: String,
    },
    /// Wrong number of elements.
    InvalidLength {
        /// Elements found.
        len: usize,
        /// What the type expected.
        expected: String,
    },
    /// Enum tag that the type does not declare.
    UnknownVariant {
        /// The tag found.
        variant: String,
        /// Declared variants.
        expected: &'static [&'static str],
    },
    /// A type's own `Deserialize` error (for example a `try_from` failure).
    Custom(String),
}

/// A typed decode error with its structural location.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DecodeError {
    /// What is wrong.
    pub kind: DecodeErrorKind,
    /// Pointer to the offending value, relative to the decoded root.
    pub pointer: JsonPointer,
    /// Origin of the offending token (the key token for unknown fields).
    pub origin: Origin,
    located: bool,
}

impl DecodeError {
    fn new(kind: DecodeErrorKind) -> Self {
        Self {
            kind,
            pointer: JsonPointer::root(),
            origin: Origin::SYNTHETIC,
            located: false,
        }
    }

    /// Sets the location unless a deeper frame already did.
    fn locate(mut self, pointer: &JsonPointer, origin: Origin) -> Self {
        if !self.located {
            self.pointer = pointer.clone();
            self.origin = origin;
            self.located = true;
        }
        self
    }
}

impl fmt::Display for DecodeErrorKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::UnknownField { field, .. } => write!(f, "unknown field `{field}`"),
            Self::MissingField { field } => write!(f, "missing field `{field}`"),
            Self::DuplicateField { field } => write!(f, "duplicate field `{field}`"),
            Self::InvalidType { found, expected } => {
                write!(f, "invalid type: {found}, expected {expected}")
            }
            Self::InvalidValue { found, expected } => {
                write!(f, "invalid value: {found}, expected {expected}")
            }
            Self::InvalidLength { len, expected } => {
                write!(f, "invalid length {len}, expected {expected}")
            }
            Self::UnknownVariant { variant, .. } => write!(f, "unknown variant `{variant}`"),
            Self::Custom(msg) => f.write_str(msg),
        }
    }
}

impl DecodeError {
    /// A closest-match hint for an unknown field or variant, drawn from the
    /// names the type declares.
    #[must_use]
    pub fn suggestion(&self) -> Option<&'static str> {
        match &self.kind {
            DecodeErrorKind::UnknownField { field, expected } => {
                crate::suggest::closest(field, expected.iter().copied())
            }
            DecodeErrorKind::UnknownVariant { variant, expected } => {
                crate::suggest::closest(variant, expected.iter().copied())
            }
            _ => None,
        }
    }
}

impl fmt::Display for DecodeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{} at `{}`", self.kind, self.pointer)
    }
}

impl std::error::Error for DecodeError {}

impl de::Error for DecodeError {
    fn custom<T: fmt::Display>(msg: T) -> Self {
        Self::new(DecodeErrorKind::Custom(msg.to_string()))
    }
    fn invalid_type(unexp: de::Unexpected<'_>, exp: &dyn de::Expected) -> Self {
        Self::new(DecodeErrorKind::InvalidType {
            found: unexp.to_string(),
            expected: exp.to_string(),
        })
    }
    fn invalid_value(unexp: de::Unexpected<'_>, exp: &dyn de::Expected) -> Self {
        Self::new(DecodeErrorKind::InvalidValue {
            found: unexp.to_string(),
            expected: exp.to_string(),
        })
    }
    fn invalid_length(len: usize, exp: &dyn de::Expected) -> Self {
        Self::new(DecodeErrorKind::InvalidLength {
            len,
            expected: exp.to_string(),
        })
    }
    fn unknown_variant(variant: &str, expected: &'static [&'static str]) -> Self {
        Self::new(DecodeErrorKind::UnknownVariant {
            variant: variant.to_owned(),
            expected,
        })
    }
    fn unknown_field(field: &str, expected: &'static [&'static str]) -> Self {
        Self::new(DecodeErrorKind::UnknownField {
            field: field.to_owned(),
            expected,
        })
    }
    fn missing_field(field: &'static str) -> Self {
        Self::new(DecodeErrorKind::MissingField { field })
    }
    fn duplicate_field(field: &'static str) -> Self {
        Self::new(DecodeErrorKind::DuplicateField { field })
    }
}

struct Ctx {
    mode: DecodeMode,
    skipped: RefCell<Vec<JsonPointer>>,
}

/// Strictly decodes `node` as `T`; error pointers are relative to `node`.
pub fn decode<T: DeserializeOwned>(node: &JsonNode) -> Result<T, DecodeError> {
    let cx = Ctx {
        mode: DecodeMode::Strict,
        skipped: RefCell::new(Vec::new()),
    };
    T::deserialize(NodeDe::root(node, &cx))
}

/// Leniently decodes `node` as `T`, returning every skipped unknown field.
pub fn decode_lenient<T: DeserializeOwned>(
    node: &JsonNode,
) -> Result<(T, Vec<JsonPointer>), DecodeError> {
    let cx = Ctx {
        mode: DecodeMode::Lenient,
        skipped: RefCell::new(Vec::new()),
    };
    let value = T::deserialize(NodeDe::root(node, &cx))?;
    Ok((value, cx.skipped.into_inner()))
}

struct NodeDe<'de, 'c> {
    node: &'de JsonNode,
    ptr: JsonPointer,
    key_origin: Option<Origin>,
    /// Fields of the struct this value is a member of, for an unknown-field
    /// error (empty for a map entry, an item or the root).
    siblings: &'static [&'static str],
    cx: &'c Ctx,
}

impl<'de, 'c> NodeDe<'de, 'c> {
    fn root(node: &'de JsonNode, cx: &'c Ctx) -> Self {
        Self {
            node,
            ptr: JsonPointer::root(),
            key_origin: None,
            siblings: &[],
            cx,
        }
    }

    fn child(&self, node: &'de JsonNode, token: String, key_origin: Option<Origin>) -> Self {
        Self {
            node,
            ptr: self.ptr.child(token),
            key_origin,
            siblings: &[],
            cx: self.cx,
        }
    }

    fn fail(&self, err: DecodeError) -> DecodeError {
        err.locate(&self.ptr, self.node.origin)
    }
}

impl<'de> de::Deserializer<'de> for NodeDe<'de, '_> {
    type Error = DecodeError;

    fn deserialize_any<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, DecodeError> {
        let result = match &self.node.kind {
            JsonKind::Null => visitor.visit_unit(),
            JsonKind::Bool(b) => visitor.visit_bool(*b),
            JsonKind::Number(n) => {
                if let Some(u) = n.as_u64() {
                    visitor.visit_u64(u)
                } else if let Some(i) = n.as_i64() {
                    visitor.visit_i64(i)
                } else {
                    visitor.visit_f64(n.as_f64().unwrap_or(f64::NAN))
                }
            }
            JsonKind::String(s) => visitor.visit_borrowed_str(s),
            JsonKind::Array(items) => {
                let mut seq = SeqDe {
                    parent: &self,
                    items: items.iter().enumerate(),
                };
                let value = visitor.visit_seq(&mut seq);
                match value {
                    Ok(_) if seq.items.len() > 0 => Err(de::Error::invalid_length(
                        items.len(),
                        &"fewer elements in array",
                    )),
                    other => other,
                }
            }
            JsonKind::Object(members) => visitor.visit_map(MapDe {
                parent: &self,
                members: members.iter().collect::<Vec<_>>().into_iter(),
                current: None,
                fields: &[],
            }),
        };
        result.map_err(|e| self.fail(e))
    }

    fn deserialize_struct<V: Visitor<'de>>(
        self,
        _name: &'static str,
        fields: &'static [&'static str],
        visitor: V,
    ) -> Result<V::Value, DecodeError> {
        if matches!(self.node.kind, JsonKind::Array(_)) {
            return Err(self.fail(de::Error::invalid_type(
                de::Unexpected::Seq,
                &"an object with named fields",
            )));
        }
        let JsonKind::Object(members) = &self.node.kind else {
            return de::Deserializer::deserialize_any(self, visitor);
        };
        let kept = if self.cx.mode == DecodeMode::Strict {
            // Every key reaches the type; one it ignores fails in
            // `deserialize_ignored_any`, naming `fields`.
            members.iter().collect()
        } else {
            // Lenient: skip (and report) undeclared keys before the type
            // sees them, so even `deny_unknown_fields` types read newer files.
            let mut kept = Vec::with_capacity(members.len());
            for m in members {
                if fields.contains(&m.key.as_str()) {
                    kept.push(m);
                } else {
                    self.cx
                        .skipped
                        .borrow_mut()
                        .push(self.ptr.child(m.key.clone()));
                }
            }
            kept
        };
        let result = visitor.visit_map(MapDe {
            parent: &self,
            members: kept.into_iter(),
            current: None,
            fields,
        });
        result.map_err(|e| self.fail(e))
    }

    fn deserialize_option<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, DecodeError> {
        match self.node.kind {
            JsonKind::Null => visitor.visit_none().map_err(|e| self.fail(e)),
            _ => visitor.visit_some(self),
        }
    }

    fn deserialize_newtype_struct<V: Visitor<'de>>(
        self,
        _name: &'static str,
        visitor: V,
    ) -> Result<V::Value, DecodeError> {
        visitor.visit_newtype_struct(self)
    }

    fn deserialize_enum<V: Visitor<'de>>(
        self,
        _name: &'static str,
        _variants: &'static [&'static str],
        visitor: V,
    ) -> Result<V::Value, DecodeError> {
        let result = match &self.node.kind {
            JsonKind::String(s) => visitor.visit_enum(
                IntoDeserializer::<DecodeError>::into_deserializer(s.as_str()),
            ),
            JsonKind::Object(members) if members.len() == 1 => visitor.visit_enum(EnumDe {
                parent: &self,
                member: &members[0],
            }),
            _ => Err(de::Error::invalid_type(
                unexpected(self.node),
                &"a variant name or a single-key object",
            )),
        };
        result.map_err(|e| self.fail(e))
    }

    fn deserialize_ignored_any<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, DecodeError> {
        match self.cx.mode {
            DecodeMode::Strict => {
                let field = self.ptr.tokens().last().cloned().unwrap_or_default();
                let origin = self.key_origin.unwrap_or(self.node.origin);
                Err(DecodeError::new(DecodeErrorKind::UnknownField {
                    field,
                    expected: self.siblings,
                })
                .locate(&self.ptr, origin))
            }
            DecodeMode::Lenient => {
                self.cx.skipped.borrow_mut().push(self.ptr.clone());
                visitor.visit_unit()
            }
        }
    }

    forward_to_deserialize_any! {
        bool i8 i16 i32 i64 i128 u8 u16 u32 u64 u128 f32 f64 char str string
        bytes byte_buf unit unit_struct seq tuple tuple_struct map identifier
    }
}

fn unexpected(node: &JsonNode) -> de::Unexpected<'_> {
    match &node.kind {
        JsonKind::Null => de::Unexpected::Unit,
        JsonKind::Bool(b) => de::Unexpected::Bool(*b),
        JsonKind::Number(n) => n
            .as_u64()
            .map(de::Unexpected::Unsigned)
            .or_else(|| n.as_i64().map(de::Unexpected::Signed))
            .unwrap_or_else(|| de::Unexpected::Float(n.as_f64().unwrap_or(f64::NAN))),
        JsonKind::String(s) => de::Unexpected::Str(s),
        JsonKind::Array(_) => de::Unexpected::Seq,
        JsonKind::Object(_) => de::Unexpected::Map,
    }
}

struct SeqDe<'p, 'de, 'c> {
    parent: &'p NodeDe<'de, 'c>,
    items: std::iter::Enumerate<std::slice::Iter<'de, JsonNode>>,
}

impl<'de> SeqAccess<'de> for &mut SeqDe<'_, 'de, '_> {
    type Error = DecodeError;

    fn next_element_seed<T: DeserializeSeed<'de>>(
        &mut self,
        seed: T,
    ) -> Result<Option<T::Value>, DecodeError> {
        let Some((index, node)) = self.items.next() else {
            return Ok(None);
        };
        let child = self.parent.child(node, index.to_string(), None);
        let ptr = child.ptr.clone();
        seed.deserialize(child)
            .map(Some)
            .map_err(|e| e.locate(&ptr, node.origin))
    }

    fn size_hint(&self) -> Option<usize> {
        Some(self.items.len())
    }
}

struct MapDe<'p, 'de, 'c> {
    parent: &'p NodeDe<'de, 'c>,
    members: std::vec::IntoIter<&'de Member>,
    current: Option<&'de Member>,
    /// The struct's fields (empty for a map).
    fields: &'static [&'static str],
}

impl<'de> MapAccess<'de> for MapDe<'_, 'de, '_> {
    type Error = DecodeError;

    fn next_key_seed<K: DeserializeSeed<'de>>(
        &mut self,
        seed: K,
    ) -> Result<Option<K::Value>, DecodeError> {
        let Some(member) = self.members.next() else {
            return Ok(None);
        };
        self.current = Some(member);
        let ptr = self.parent.ptr.child(member.key.clone());
        seed.deserialize(KeyDe { key: &member.key })
            .map(Some)
            .map_err(|e| e.locate(&ptr, member.key_origin))
    }

    fn next_value_seed<V: DeserializeSeed<'de>>(
        &mut self,
        seed: V,
    ) -> Result<V::Value, DecodeError> {
        let Some(member) = self.current.take() else {
            return Err(de::Error::custom("map value requested before its key"));
        };
        let mut child =
            self.parent
                .child(&member.value, member.key.clone(), Some(member.key_origin));
        child.siblings = self.fields;
        let ptr = child.ptr.clone();
        seed.deserialize(child)
            .map_err(|e| e.locate(&ptr, member.value.origin))
    }

    fn size_hint(&self) -> Option<usize> {
        Some(self.members.len())
    }
}

struct EnumDe<'p, 'de, 'c> {
    parent: &'p NodeDe<'de, 'c>,
    member: &'de Member,
}

impl<'de, 'c> EnumAccess<'de> for EnumDe<'_, 'de, 'c> {
    type Error = DecodeError;
    type Variant = NodeDe<'de, 'c>;

    fn variant_seed<V: DeserializeSeed<'de>>(
        self,
        seed: V,
    ) -> Result<(V::Value, Self::Variant), DecodeError> {
        let ptr = self.parent.ptr.child(self.member.key.clone());
        let tag = seed
            .deserialize(KeyDe {
                key: &self.member.key,
            })
            .map_err(|e| e.locate(&ptr, self.member.key_origin))?;
        let payload = self.parent.child(
            &self.member.value,
            self.member.key.clone(),
            Some(self.member.key_origin),
        );
        Ok((tag, payload))
    }
}

impl<'de> VariantAccess<'de> for NodeDe<'de, '_> {
    type Error = DecodeError;

    fn unit_variant(self) -> Result<(), DecodeError> {
        de::Deserialize::deserialize(self)
    }

    fn newtype_variant_seed<T: DeserializeSeed<'de>>(
        self,
        seed: T,
    ) -> Result<T::Value, DecodeError> {
        seed.deserialize(self)
    }

    fn tuple_variant<V: Visitor<'de>>(
        self,
        _len: usize,
        visitor: V,
    ) -> Result<V::Value, DecodeError> {
        de::Deserializer::deserialize_any(self, visitor)
    }

    fn struct_variant<V: Visitor<'de>>(
        self,
        fields: &'static [&'static str],
        visitor: V,
    ) -> Result<V::Value, DecodeError> {
        de::Deserializer::deserialize_struct(self, "", fields, visitor)
    }
}

/// Deserializes an object key: strings as-is, integers parsed from the key.
struct KeyDe<'de> {
    key: &'de str,
}

macro_rules! key_int {
    ($($method:ident => $ty:ty, $visit:ident;)*) => {
        $(
            fn $method<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, DecodeError> {
                match self.key.parse::<$ty>() {
                    Ok(n) => visitor.$visit(n),
                    Err(_) => Err(de::Error::invalid_type(de::Unexpected::Str(self.key), &visitor)),
                }
            }
        )*
    };
}

impl<'de> de::Deserializer<'de> for KeyDe<'de> {
    type Error = DecodeError;

    fn deserialize_any<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, DecodeError> {
        visitor.visit_borrowed_str(self.key)
    }

    key_int! {
        deserialize_u8 => u64, visit_u64;
        deserialize_u16 => u64, visit_u64;
        deserialize_u32 => u64, visit_u64;
        deserialize_u64 => u64, visit_u64;
        deserialize_i8 => i64, visit_i64;
        deserialize_i16 => i64, visit_i64;
        deserialize_i32 => i64, visit_i64;
        deserialize_i64 => i64, visit_i64;
    }

    fn deserialize_option<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, DecodeError> {
        visitor.visit_some(self)
    }

    fn deserialize_newtype_struct<V: Visitor<'de>>(
        self,
        _name: &'static str,
        visitor: V,
    ) -> Result<V::Value, DecodeError> {
        visitor.visit_newtype_struct(self)
    }

    fn deserialize_enum<V: Visitor<'de>>(
        self,
        _name: &'static str,
        _variants: &'static [&'static str],
        visitor: V,
    ) -> Result<V::Value, DecodeError> {
        visitor.visit_enum(IntoDeserializer::<DecodeError>::into_deserializer(self.key))
    }

    forward_to_deserialize_any! {
        bool i128 u128 f32 f64 char str string bytes byte_buf unit unit_struct
        seq tuple tuple_struct map struct identifier ignored_any
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::json::FileId;
    use crate::parse::parse;
    use serde::Deserialize;
    use std::collections::BTreeMap;

    #[derive(Debug, Deserialize, PartialEq)]
    struct Loose {
        a: u8,
        #[serde(default)]
        tags: BTreeMap<u16, String>,
        mode: Option<Mode>,
    }

    #[derive(Debug, Deserialize, PartialEq)]
    #[serde(rename_all = "snake_case")]
    enum Mode {
        Fast,
        Slow { factor: u8 },
    }

    fn node(text: &str) -> JsonNode {
        parse(FileId(0), text).expect("valid json")
    }

    #[test]
    fn named_structs_reject_positional_fields_but_tuples_and_lists_keep_them() {
        #[derive(Debug, Deserialize, PartialEq)]
        struct Pair(u8, bool);
        assert_eq!(decode::<Pair>(&node("[7,true]")).unwrap(), Pair(7, true));
        assert_eq!(decode::<Vec<u8>>(&node("[1,2]")).unwrap(), [1, 2]);
        assert_eq!(decode::<[u8; 2]>(&node("[1,2]")).unwrap(), [1, 2]);
        for (text, pointer, span) in [
            ("[7,{},null]", "", "[7,{},null]"),
            (r#"{"a":1,"mode":{"slow":[4]}}"#, "/mode/slow", "[4]"),
        ] {
            let input = node(text);
            for err in [
                decode::<Loose>(&input).unwrap_err(),
                decode_lenient::<Loose>(&input).unwrap_err(),
            ] {
                assert!(matches!(err.kind, DecodeErrorKind::InvalidType { .. }));
                assert_eq!(err.pointer.to_string(), pointer);
                assert_eq!(&text[err.origin.span.start..err.origin.span.end], span);
            }
        }
    }

    #[test]
    fn unknown_fields_fail_without_deny_unknown_fields() {
        let text = r#"{"a": 1, "zzz": true}"#;
        let err = decode::<Loose>(&node(text)).expect_err("strict");
        assert!(matches!(&err.kind, DecodeErrorKind::UnknownField { field, .. } if field == "zzz"));
        assert_eq!(err.pointer.to_string(), "/zzz");
        assert_eq!(&text[err.origin.span.start..err.origin.span.end], "\"zzz\"");
    }

    #[test]
    fn lenient_mode_reports_every_skipped_pointer() {
        let (value, skipped) = decode_lenient::<Loose>(&node(
            r#"{"a": 1, "x": 1, "mode": {"slow": {"factor": 2, "y": 0}}}"#,
        ))
        .expect("lenient");
        assert_eq!(value.mode, Some(Mode::Slow { factor: 2 }));
        let skipped: Vec<String> = skipped.iter().map(ToString::to_string).collect();
        assert_eq!(skipped, ["/x", "/mode/slow/y"]);
    }

    #[test]
    fn deep_errors_carry_pointer_and_token_span() {
        let text = r#"{"a": 300}"#;
        let err = decode::<Loose>(&node(text)).expect_err("range");
        assert!(matches!(err.kind, DecodeErrorKind::InvalidValue { .. }));
        assert_eq!(err.pointer.to_string(), "/a");
        assert_eq!(&text[err.origin.span.start..err.origin.span.end], "300");

        let text = r#"{"a": 1, "tags": {"7": "x", "seven": "y"}}"#;
        let err = decode::<Loose>(&node(text)).expect_err("key type");
        assert!(matches!(err.kind, DecodeErrorKind::InvalidType { .. }));
        assert_eq!(err.pointer.to_string(), "/tags/seven");
    }

    #[test]
    fn missing_fields_point_at_the_object() {
        let err = decode::<Loose>(&node(r#"{"tags": {}}"#)).expect_err("missing a");
        assert_eq!(err.kind, DecodeErrorKind::MissingField { field: "a" });
        assert!(err.pointer.is_root());
    }

    #[test]
    fn enums_decode_from_strings_and_single_key_objects() {
        let v: Loose = decode(&node(r#"{"a": 1, "mode": "fast"}"#)).expect("unit");
        assert_eq!(v.mode, Some(Mode::Fast));
        let err = decode::<Loose>(&node(r#"{"a": 1, "mode": "medium"}"#)).expect_err("variant");
        assert!(matches!(err.kind, DecodeErrorKind::UnknownVariant { .. }));
        assert_eq!(err.pointer.to_string(), "/mode");
    }

    #[derive(Debug, Deserialize)]
    #[serde(deny_unknown_fields)]
    #[allow(dead_code)]
    struct Priced {
        price: u8,
        name: String,
    }

    #[test]
    fn unknown_fields_suggest_the_closest_declared_name() {
        let err = decode::<Priced>(&node(r#"{"prise": 1, "name": "a"}"#)).expect_err("typo");
        assert_eq!(err.suggestion(), Some("price"));
        let err = decode::<Priced>(&node(r#"{"colour": 1}"#)).expect_err("unrelated");
        assert_eq!(err.suggestion(), None);
        let err = decode::<Loose>(&node(r#"{"a": 1, "mode": "fats"}"#)).expect_err("variant");
        assert_eq!(err.suggestion(), Some("fast"));
    }

    #[test]
    fn extra_tuple_elements_are_an_error() {
        let err = decode::<(u8, u8)>(&node("[1, 2, 3]")).expect_err("too long");
        assert!(matches!(
            err.kind,
            DecodeErrorKind::InvalidLength { len: 3, .. }
        ));
    }
}
