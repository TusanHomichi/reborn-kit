//! Strict recursive-descent JSON parser producing spanned [`JsonNode`] trees.
//!
//! Stricter than `serde_json` where silence would hide a mod bug: duplicate
//! object keys are an error at every depth (serde keeps the last one, so a
//! patch naming one record twice would silently collapse), nesting depth is
//! capped, and integer tokens that do not fit `i64`/`u64` are an error rather
//! than a lossy float. `-0` is the integer zero; only a fraction or an
//! exponent makes a float token.

use crate::json::{FileId, JsonKind, JsonNode, Member, Origin, Span};
use serde_json::Number;
use std::collections::HashMap;
use std::fmt;

/// Deepest array/object nesting accepted.
pub const MAX_DEPTH: usize = 128;

/// Member count from which an object indexes its keys for duplicate checks.
const INDEX_FROM: usize = 16;

/// Why a file is not valid JSON.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum SyntaxErrorKind {
    /// Input ended inside a value.
    UnexpectedEnd,
    /// A character that cannot start or continue the current token.
    UnexpectedChar(char),
    /// Text after the top-level value.
    TrailingCharacters,
    /// Backslash escape that JSON does not define.
    InvalidEscape,
    /// `\u` escape that is not four hex digits or is an unpaired surrogate.
    InvalidUnicodeEscape,
    /// Raw control character inside a string.
    ControlCharacterInString,
    /// Malformed number token.
    InvalidNumber,
    /// Integer token outside `i64`/`u64`, or a float that overflows `f64`.
    NumberOutOfRange,
    /// The same key appears twice in one object.
    DuplicateKey {
        /// The repeated key.
        key: String,
        /// Span of the first occurrence.
        first: Span,
    },
    /// Nesting deeper than [`MAX_DEPTH`].
    TooDeep,
    /// The bytes are not UTF-8.
    NotUtf8,
}

/// A syntax error and the byte span it covers.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SyntaxError {
    /// What is wrong.
    pub kind: SyntaxErrorKind,
    /// Where (byte span in the file text).
    pub span: Span,
}

impl fmt::Display for SyntaxError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match &self.kind {
            SyntaxErrorKind::UnexpectedEnd => f.write_str("unexpected end of input"),
            SyntaxErrorKind::UnexpectedChar(c) => write!(f, "unexpected character {c:?}"),
            SyntaxErrorKind::TrailingCharacters => f.write_str("trailing characters after value"),
            SyntaxErrorKind::InvalidEscape => f.write_str("invalid escape"),
            SyntaxErrorKind::InvalidUnicodeEscape => f.write_str("invalid \\u escape"),
            SyntaxErrorKind::ControlCharacterInString => {
                f.write_str("control character inside string")
            }
            SyntaxErrorKind::InvalidNumber => f.write_str("invalid number"),
            SyntaxErrorKind::NumberOutOfRange => f.write_str("number out of range"),
            SyntaxErrorKind::DuplicateKey { key, .. } => write!(f, "duplicate key {key:?}"),
            SyntaxErrorKind::TooDeep => write!(f, "nesting deeper than {MAX_DEPTH}"),
            SyntaxErrorKind::NotUtf8 => f.write_str("file is not UTF-8"),
        }
    }
}

impl std::error::Error for SyntaxError {}

/// Parses `text` (the contents of `file`) into a spanned node tree.
pub fn parse(file: FileId, text: &str) -> Result<JsonNode, SyntaxError> {
    let mut parser = Parser {
        file,
        bytes: text.as_bytes(),
        text,
        pos: 0,
    };
    parser.skip_ws();
    let node = parser.value(0)?;
    parser.skip_ws();
    if parser.pos < parser.bytes.len() {
        return Err(parser.error_here(SyntaxErrorKind::TrailingCharacters));
    }
    Ok(node)
}

struct Parser<'a> {
    file: FileId,
    bytes: &'a [u8],
    text: &'a str,
    pos: usize,
}

impl Parser<'_> {
    fn origin(&self, start: usize) -> Origin {
        Origin {
            file: self.file,
            span: Span::new(start, self.pos),
        }
    }

    fn error_here(&self, kind: SyntaxErrorKind) -> SyntaxError {
        let end = self
            .text
            .ceil_char_boundary((self.pos + 1).min(self.bytes.len()));
        SyntaxError {
            kind,
            span: Span::new(self.pos, end.max(self.pos)),
        }
    }

    fn unexpected(&self) -> SyntaxError {
        match self.text[self.pos..].chars().next() {
            Some(c) => self.error_here(SyntaxErrorKind::UnexpectedChar(c)),
            None => self.error_here(SyntaxErrorKind::UnexpectedEnd),
        }
    }

    fn peek(&self) -> Option<u8> {
        self.bytes.get(self.pos).copied()
    }

    fn skip_ws(&mut self) {
        while let Some(b' ' | b'\t' | b'\n' | b'\r') = self.peek() {
            self.pos += 1;
        }
    }

    fn expect_byte(&mut self, byte: u8) -> Result<(), SyntaxError> {
        if self.peek() == Some(byte) {
            self.pos += 1;
            Ok(())
        } else {
            Err(self.unexpected())
        }
    }

    fn value(&mut self, depth: usize) -> Result<JsonNode, SyntaxError> {
        let start = self.pos;
        match self.peek() {
            None => Err(self.error_here(SyntaxErrorKind::UnexpectedEnd)),
            Some(b'{') => self.object(depth),
            Some(b'[') => self.array(depth),
            Some(b'"') => {
                let s = self.string()?;
                Ok(JsonNode::new(self.origin(start), JsonKind::String(s)))
            }
            Some(b't') => self.literal(b"true", JsonKind::Bool(true)),
            Some(b'f') => self.literal(b"false", JsonKind::Bool(false)),
            Some(b'n') => self.literal(b"null", JsonKind::Null),
            Some(b'-' | b'0'..=b'9') => self.number(),
            Some(_) => Err(self.unexpected()),
        }
    }

    fn literal(&mut self, word: &[u8], kind: JsonKind) -> Result<JsonNode, SyntaxError> {
        let start = self.pos;
        for &expected in word {
            if self.peek() != Some(expected) {
                return Err(self.unexpected());
            }
            self.pos += 1;
        }
        Ok(JsonNode::new(self.origin(start), kind))
    }

    fn enter(&self, depth: usize) -> Result<usize, SyntaxError> {
        if depth >= MAX_DEPTH {
            Err(self.error_here(SyntaxErrorKind::TooDeep))
        } else {
            Ok(depth + 1)
        }
    }

    fn array(&mut self, depth: usize) -> Result<JsonNode, SyntaxError> {
        let depth = self.enter(depth)?;
        let start = self.pos;
        self.pos += 1;
        let mut items = Vec::new();
        self.skip_ws();
        if self.peek() == Some(b']') {
            self.pos += 1;
            return Ok(JsonNode::new(self.origin(start), JsonKind::Array(items)));
        }
        loop {
            self.skip_ws();
            items.push(self.value(depth)?);
            self.skip_ws();
            match self.peek() {
                Some(b',') => self.pos += 1,
                Some(b']') => {
                    self.pos += 1;
                    return Ok(JsonNode::new(self.origin(start), JsonKind::Array(items)));
                }
                _ => return Err(self.unexpected()),
            }
        }
    }

    fn object(&mut self, depth: usize) -> Result<JsonNode, SyntaxError> {
        let depth = self.enter(depth)?;
        let start = self.pos;
        self.pos += 1;
        let mut members: Vec<Member> = Vec::new();
        // Small objects scan their members; a large one switches to an index
        // so duplicate detection stays linear in the object's size.
        let mut index: Option<HashMap<String, usize>> = None;
        self.skip_ws();
        if self.peek() == Some(b'}') {
            self.pos += 1;
            return Ok(JsonNode::new(self.origin(start), JsonKind::Object(members)));
        }
        loop {
            self.skip_ws();
            if self.peek() != Some(b'"') {
                return Err(self.unexpected());
            }
            let key_start = self.pos;
            let key = self.string()?;
            let key_origin = self.origin(key_start);
            let seen = match &mut index {
                Some(index) => index.get(&key).copied(),
                None => members.iter().position(|m| m.key == key),
            };
            if let Some(first) = seen.map(|i| &members[i]) {
                return Err(SyntaxError {
                    kind: SyntaxErrorKind::DuplicateKey {
                        key,
                        first: first.key_origin.span,
                    },
                    span: key_origin.span,
                });
            }
            self.skip_ws();
            self.expect_byte(b':')?;
            self.skip_ws();
            let value = self.value(depth)?;
            if index.is_none() && members.len() >= INDEX_FROM {
                index = Some(
                    members
                        .iter()
                        .enumerate()
                        .map(|(i, m)| (m.key.clone(), i))
                        .collect(),
                );
            }
            if let Some(index) = &mut index {
                index.insert(key.clone(), members.len());
            }
            members.push(Member {
                key,
                key_origin,
                value,
            });
            self.skip_ws();
            match self.peek() {
                Some(b',') => self.pos += 1,
                Some(b'}') => {
                    self.pos += 1;
                    return Ok(JsonNode::new(self.origin(start), JsonKind::Object(members)));
                }
                _ => return Err(self.unexpected()),
            }
        }
    }

    fn string(&mut self) -> Result<String, SyntaxError> {
        self.pos += 1; // opening quote
        let mut out = String::new();
        loop {
            let run_start = self.pos;
            while let Some(b) = self.peek() {
                if b == b'"' || b == b'\\' || b < 0x20 {
                    break;
                }
                self.pos += 1;
            }
            out.push_str(&self.text[run_start..self.pos]);
            match self.peek() {
                None => return Err(self.error_here(SyntaxErrorKind::UnexpectedEnd)),
                Some(b'"') => {
                    self.pos += 1;
                    return Ok(out);
                }
                Some(b'\\') => {
                    self.pos += 1;
                    self.escape(&mut out)?;
                }
                Some(_) => return Err(self.error_here(SyntaxErrorKind::ControlCharacterInString)),
            }
        }
    }

    fn escape(&mut self, out: &mut String) -> Result<(), SyntaxError> {
        let Some(b) = self.peek() else {
            return Err(self.error_here(SyntaxErrorKind::UnexpectedEnd));
        };
        self.pos += 1;
        match b {
            b'"' => out.push('"'),
            b'\\' => out.push('\\'),
            b'/' => out.push('/'),
            b'b' => out.push('\u{8}'),
            b'f' => out.push('\u{c}'),
            b'n' => out.push('\n'),
            b'r' => out.push('\r'),
            b't' => out.push('\t'),
            b'u' => {
                let first = self.hex4()?;
                let code = if (0xD800..0xDC00).contains(&first) {
                    if self.peek() != Some(b'\\') || self.bytes.get(self.pos + 1) != Some(&b'u') {
                        return Err(self.error_here(SyntaxErrorKind::InvalidUnicodeEscape));
                    }
                    self.pos += 2;
                    let second = self.hex4()?;
                    if !(0xDC00..0xE000).contains(&second) {
                        return Err(self.error_here(SyntaxErrorKind::InvalidUnicodeEscape));
                    }
                    0x10000 + ((first - 0xD800) << 10) + (second - 0xDC00)
                } else {
                    first
                };
                let c = char::from_u32(code)
                    .ok_or_else(|| self.error_here(SyntaxErrorKind::InvalidUnicodeEscape))?;
                out.push(c);
            }
            _ => {
                self.pos -= 1;
                return Err(self.error_here(SyntaxErrorKind::InvalidEscape));
            }
        }
        Ok(())
    }

    fn hex4(&mut self) -> Result<u32, SyntaxError> {
        let mut value = 0u32;
        for _ in 0..4 {
            let digit = self
                .peek()
                .and_then(|b| char::from(b).to_digit(16))
                .ok_or_else(|| self.error_here(SyntaxErrorKind::InvalidUnicodeEscape))?;
            value = value * 16 + digit;
            self.pos += 1;
        }
        Ok(value)
    }

    fn digits(&mut self) -> usize {
        let start = self.pos;
        while let Some(b'0'..=b'9') = self.peek() {
            self.pos += 1;
        }
        self.pos - start
    }

    fn number(&mut self) -> Result<JsonNode, SyntaxError> {
        let start = self.pos;
        let invalid = |p: &Self| SyntaxError {
            kind: SyntaxErrorKind::InvalidNumber,
            span: Span::new(start, p.pos.max(start + 1)),
        };
        if self.peek() == Some(b'-') {
            self.pos += 1;
        }
        let int_start = self.pos;
        let int_digits = self.digits();
        if int_digits == 0 || (int_digits > 1 && self.bytes[int_start] == b'0') {
            return Err(invalid(self));
        }
        let mut is_float = false;
        if self.peek() == Some(b'.') {
            self.pos += 1;
            is_float = true;
            if self.digits() == 0 {
                return Err(invalid(self));
            }
        }
        if let Some(b'e' | b'E') = self.peek() {
            self.pos += 1;
            is_float = true;
            if let Some(b'+' | b'-') = self.peek() {
                self.pos += 1;
            }
            if self.digits() == 0 {
                return Err(invalid(self));
            }
        }
        let token = &self.text[start..self.pos];
        let out_of_range = SyntaxError {
            kind: SyntaxErrorKind::NumberOutOfRange,
            span: Span::new(start, self.pos),
        };
        let number = if is_float {
            let value: f64 = token.parse().map_err(|_| invalid(self))?;
            Number::from_f64(value).ok_or(out_of_range)?
        } else if token.starts_with('-') {
            Number::from(token.parse::<i64>().map_err(|_| out_of_range)?)
        } else {
            Number::from(token.parse::<u64>().map_err(|_| out_of_range)?)
        };
        Ok(JsonNode::new(self.origin(start), JsonKind::Number(number)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn p(text: &str) -> Result<JsonNode, SyntaxError> {
        parse(FileId(0), text)
    }

    #[test]
    fn spans_cover_tokens() {
        let text = r#"{ "a": [1, "x"], "b": null }"#;
        let node = p(text).expect("valid");
        let a = node.member("a").expect("a");
        assert_eq!(
            &text[a.key_origin.span.start..a.key_origin.span.end],
            "\"a\""
        );
        assert_eq!(
            &text[a.value.origin.span.start..a.value.origin.span.end],
            "[1, \"x\"]"
        );
    }

    #[test]
    fn duplicate_keys_are_rejected_with_both_spans() {
        let text = r#"{"k": 1, "k": 2}"#;
        let err = p(text).expect_err("duplicate");
        let SyntaxErrorKind::DuplicateKey { key, first } = err.kind else {
            panic!("wrong kind: {err:?}");
        };
        assert_eq!(key, "k");
        assert_eq!(first, Span::new(1, 4));
        assert_eq!(err.span, Span::new(9, 12));
    }

    #[test]
    fn duplicate_root_keys_fail_deterministically() {
        let text = r#"{"price": 1, "name": "a", "price": 2}"#;
        for _ in 0..3 {
            let err = p(text).expect_err("duplicate at the root");
            assert_eq!(
                err.kind,
                SyntaxErrorKind::DuplicateKey {
                    key: "price".to_owned(),
                    first: Span::new(1, 8),
                }
            );
            assert_eq!(&text[err.span.start..err.span.end], "\"price\"");
        }
    }

    #[test]
    fn duplicate_nested_keys_fail_at_every_depth() {
        let text = r#"{"7": {"stats": {"atk": 1, "def": 2, "atk": 3}}}"#;
        let err = p(text).expect_err("duplicate two levels down");
        let SyntaxErrorKind::DuplicateKey { key, first } = err.kind else {
            panic!("wrong kind: {err:?}");
        };
        assert_eq!(key, "atk");
        assert_eq!(&text[first.start..first.end], "\"atk\"");
        assert!(first.start < err.span.start);
        // The same key at different depths, or in sibling objects, is fine.
        assert!(p(r#"{"a": {"a": 1}, "b": {"a": 2}}"#).is_ok());
        // A patch naming one record twice is the case this closes.
        assert!(matches!(
            p(r#"{"$add": {"9": {}, "9": {}}}"#).expect_err("dup").kind,
            SyntaxErrorKind::DuplicateKey { .. }
        ));
    }

    #[test]
    fn duplicate_detection_stays_correct_past_the_index_threshold() {
        let mut members: Vec<String> = (0..40).map(|i| format!("\"k{i}\": {i}")).collect();
        let text = format!("{{{}}}", members.join(", "));
        assert!(p(&text).is_ok());
        members.push("\"k3\": 0".to_owned());
        let text = format!("{{{}}}", members.join(", "));
        let err = p(&text).expect_err("late duplicate");
        assert!(matches!(err.kind, SyntaxErrorKind::DuplicateKey { ref key, .. } if key == "k3"));
        members.pop();
        members.push("\"k39\": 0".to_owned());
        let text = format!("{{{}}}", members.join(", "));
        assert!(
            p(&text).is_err(),
            "a key added after indexing is checked too"
        );
    }

    #[test]
    fn negative_zero_is_an_integer_and_fractions_are_floats() {
        assert_eq!(p("-0").expect("int").to_value(), serde_json::json!(0));
        assert!(p("-0.0").expect("float").to_value().is_f64());
        assert!(p("1e2").expect("float").to_value().is_f64());
    }

    #[test]
    fn integers_stay_exact_and_overflow_is_an_error() {
        let node = p("18446744073709551615").expect("u64 max");
        assert_eq!(node.to_value(), serde_json::json!(u64::MAX));
        let err = p("18446744073709551616").expect_err("overflow");
        assert_eq!(err.kind, SyntaxErrorKind::NumberOutOfRange);
        assert_eq!(
            p("-1.5e2").expect("float").to_value(),
            serde_json::json!(-150.0)
        );
        assert_eq!(
            p("01").expect_err("leading zero").kind,
            SyntaxErrorKind::InvalidNumber
        );
    }

    #[test]
    fn depth_is_capped() {
        let deep = "[".repeat(MAX_DEPTH + 1) + &"]".repeat(MAX_DEPTH + 1);
        assert_eq!(
            p(&deep).expect_err("too deep").kind,
            SyntaxErrorKind::TooDeep
        );
        let ok = "[".repeat(MAX_DEPTH) + &"]".repeat(MAX_DEPTH);
        assert!(p(&ok).is_ok());
    }

    #[test]
    fn escapes_and_surrogates_decode() {
        let node = p(r#""a\né😀""#).expect("valid");
        assert_eq!(node.as_str(), Some("a\n\u{e9}\u{1F600}"));
        assert_eq!(
            p(r#""\ud83d""#).expect_err("lone").kind,
            SyntaxErrorKind::InvalidUnicodeEscape
        );
        assert_eq!(
            p(r#""\q""#).expect_err("bad").kind,
            SyntaxErrorKind::InvalidEscape
        );
        assert_eq!(
            p("{} x").expect_err("trailing").kind,
            SyntaxErrorKind::TrailingCharacters
        );
    }
}
