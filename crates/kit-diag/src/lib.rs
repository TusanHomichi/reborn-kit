//! `kit-diag`: game-agnostic diagnostics for the kit crates.
//!
//! - [`parse`]: a strict, spanned JSON parser. Duplicate object keys are an
//!   error at every depth, naming both spans, which closes the
//!   last-key-wins hole of a plain `serde_json` read.
//! - [`JsonPointer`]: RFC 6901 pointers held as decoded tokens.
//! - [`decode`] / [`decode_lenient`]: a serde `Deserializer` over spanned
//!   nodes whose errors carry a pointer and a token span; strict mode
//!   rejects unknown fields even for types without `deny_unknown_fields`.
//! - [`SourceMap`], [`Location`], [`Diagnostic`]: files by id, pointers
//!   resolved to the nearest written token, and `path:line:column`
//!   rendering.
//! - [`text`]: code-bearing text diagnostics ([`TextSpan`], [`TextDiagnostic`],
//!   [`TextReport`]) with compiler-style gutter snippets and carets for
//!   parsers that work directly with line/column locations.
//! - [`suggest`]: bounded closest-match hints ([`suggest::closest`],
//!   [`suggest::closest_case_insensitive`], [`suggest::levenshtein`]).

mod de;
mod diagnostic;
mod json;
mod parse;
mod pointer;
mod source;
pub mod suggest;
pub mod text;

pub use de::{DecodeError, DecodeErrorKind, DecodeMode, decode, decode_lenient};
pub use diagnostic::{Diagnostic, Location, Severity};
pub use json::{FileId, JsonKind, JsonNode, Member, Origin, Span, line_col};
pub use parse::{MAX_DEPTH, SyntaxError, SyntaxErrorKind, parse};
pub use pointer::JsonPointer;
pub use source::{SourceFile, SourceMap, UTF8_BOM, strip_bom};
pub use text::{TextDiagnostic, TextReport, TextSpan};

/// Parses `text` and decodes it strictly as `T`, for callers that need no
/// spans afterwards (a value read from a constant, a test fixture).
///
/// # Errors
///
/// The syntax error, or the decode error, rendered without a file.
pub fn from_str<T: serde::de::DeserializeOwned>(text: &str) -> Result<T, Diagnostic> {
    let node =
        parse(FileId::SYNTHETIC, text).map_err(|e| Diagnostic::error(e.to_string(), None))?;
    decode(&node).map_err(|e| {
        Diagnostic::error(
            e.kind.to_string(),
            Some(Location::synthetic(e.pointer.clone())),
        )
    })
}
