//! Source-located diagnostics: a typed failure resolved to a file, a byte
//! span, a JSON Pointer and a rendered `path:line:column`.

use crate::json::{FileId, JsonNode, Span, line_col};
use crate::pointer::JsonPointer;
use crate::source::SourceMap;
use std::fmt::{self, Write as _};

/// Where a failure is: a file, the token span and the value's pointer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Location {
    /// File in the [`SourceMap`] ([`FileId::SYNTHETIC`] for kit-made values).
    pub file: FileId,
    /// Byte span of the offending token.
    pub span: Span,
    /// Pointer to the offending value inside its file.
    pub pointer: JsonPointer,
}

impl Location {
    /// Resolves `pointer` inside the parsed `root` of `file` to a token span.
    /// A pointer the file does not spell out (an absent key, a value a
    /// patch replaced) lands on its deepest written ancestor, so the
    /// location still points into the right file at the nearest token.
    #[must_use]
    pub fn resolve(file: FileId, root: &JsonNode, pointer: JsonPointer) -> Self {
        let (node, _) = root.locate(&pointer);
        Self {
            file,
            span: node.origin.span,
            pointer,
        }
    }

    /// A location with no file behind it.
    #[must_use]
    pub fn synthetic(pointer: JsonPointer) -> Self {
        Self {
            file: FileId::SYNTHETIC,
            span: Span::default(),
            pointer,
        }
    }
}

/// How serious a diagnostic is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, serde::Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Severity {
    /// Worth knowing.
    Info,
    /// Allowed, but probably a mistake.
    Warning,
    /// Refused.
    Error,
}

/// A rendered-ready diagnostic.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Diagnostic {
    /// How serious.
    pub severity: Severity,
    /// What happened, in one line.
    pub message: String,
    /// Where, when known.
    pub at: Option<Location>,
    /// A fix to try (a closest-match name, a rename).
    pub help: Option<String>,
}

impl Diagnostic {
    /// An error diagnostic.
    #[must_use]
    pub fn error(message: impl Into<String>, at: Option<Location>) -> Self {
        Self {
            severity: Severity::Error,
            message: message.into(),
            at,
            help: None,
        }
    }

    /// The same diagnostic with a help line.
    #[must_use]
    pub fn with_help(mut self, help: impl Into<String>) -> Self {
        self.help = Some(help.into());
        self
    }

    /// `label/path:line:column` of the location, when it has a real file.
    #[must_use]
    pub fn position(&self, sources: &SourceMap) -> Option<String> {
        let at = self.at.as_ref()?;
        let file = sources.file(at.file)?;
        let (line, col) = line_col(&file.text, at.span.start);
        Some(format!("{}/{}:{line}:{col}", file.source_label, file.path))
    }

    /// Compiler-style rendering: severity, message, position and help.
    #[must_use]
    pub fn render(&self, sources: &SourceMap) -> String {
        let mut out = format!("{}: {}", self.severity, self.message);
        if let Some(at) = &self.at
            && !at.pointer.is_root()
        {
            let _ = write!(out, " at `{}`", at.pointer);
        }
        if let Some(pos) = self.position(sources) {
            let _ = write!(out, "\n  --> {pos}");
        }
        if let Some(help) = &self.help {
            let _ = write!(out, "\n  help: {help}");
        }
        out
    }
}

impl fmt::Display for Severity {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Info => "info",
            Self::Warning => "warning",
            Self::Error => "error",
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resolves_pointers_to_the_nearest_written_token() {
        let mut sources = SourceMap::new();
        let text = "{\n  \"items\": {\n    \"7\": {\"price\": 5}\n  }\n}";
        let (file, root) = sources
            .parse("pack", "items.json", text.as_bytes().to_vec())
            .expect("valid");
        let exact = Location::resolve(
            file,
            &root,
            JsonPointer::from_tokens(["items", "7", "price"]),
        );
        assert_eq!(&text[exact.span.start..exact.span.end], "5");
        let nearest = Location::resolve(
            file,
            &root,
            JsonPointer::from_tokens(["items", "7", "name"]),
        );
        assert_eq!(
            &text[nearest.span.start..nearest.span.end],
            "{\"price\": 5}"
        );
        let d = Diagnostic::error("unknown field", Some(exact)).with_help("did you mean `prices`?");
        assert_eq!(
            d.render(&sources),
            "error: unknown field at `/items/7/price`\n  --> pack/items.json:3:20\n  help: did you mean `prices`?"
        );
    }
}
