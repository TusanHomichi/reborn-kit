//! Code-bearing text diagnostics with compiler-style gutter snippets, carets,
//! and multi-diagnostic reports for parsers and validators that work directly
//! with line/column locations rather than a JSON [`SourceMap`](crate::SourceMap).
//!
//! All arithmetic is pure integer (zero floats).

use crate::diagnostic::Severity;
use serde::Serialize;
use std::fmt::{self, Write as _};

/// Optional 1-based text location span within a source file.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize)]
pub struct TextSpan {
    /// Logical file path or label (e.g. `"scripts/intro.script"`).
    pub file: Option<String>,
    /// 1-based line number.
    pub line: Option<usize>,
    /// 1-based column number in Unicode scalar values.
    pub column: Option<usize>,
    /// Highlighted span width in characters (at least 1 when rendered).
    pub len: usize,
}

impl TextSpan {
    /// Constructs a full file/line/column span with `line`, `column`, and `len`
    /// clamped to at least 1.
    #[must_use]
    pub fn new(file: impl Into<String>, line: usize, column: usize, len: usize) -> Self {
        Self {
            file: Some(file.into()),
            line: Some(line.max(1)),
            column: Some(column.max(1)),
            len: len.max(1),
        }
    }

    /// Constructs a file-only span (no line or column).
    #[must_use]
    pub fn file_only(file: impl Into<String>) -> Self {
        Self {
            file: Some(file.into()),
            line: None,
            column: None,
            len: 1,
        }
    }

    /// Constructs a file + 1-based line span (no column).
    #[must_use]
    pub fn line_only(file: impl Into<String>, line: usize) -> Self {
        Self {
            file: Some(file.into()),
            line: Some(line.max(1)),
            column: None,
            len: 1,
        }
    }

    /// Constructs a line/column span without a file path.
    #[must_use]
    pub fn at_line(line: usize, column: Option<usize>, len: usize) -> Self {
        Self {
            file: None,
            line: Some(line.max(1)),
            column: column.map(|c| c.max(1)),
            len: len.max(1),
        }
    }
}

impl fmt::Display for TextSpan {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match (&self.file, self.line, self.column) {
            (Some(file), Some(line), Some(col)) => write!(f, "{file}:{line}:{col}"),
            (Some(file), Some(line), None) => write!(f, "{file}:{line}"),
            (Some(file), None, _) => f.write_str(file),
            (None, Some(line), Some(col)) => write!(f, "line {line}:{col}"),
            (None, Some(line), None) => write!(f, "line {line}"),
            (None, None, _) => Ok(()),
        }
    }
}

/// Structured compiler or pack-validation diagnostic with a stable code,
/// optional [`TextSpan`], optional pre-extracted source line, and help hint.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct TextDiagnostic {
    /// Diagnostic severity.
    pub severity: Severity,
    /// Stable diagnostic code or kind (e.g. `"E001"` or `"script.unknown_op"`).
    pub code: String,
    /// Human-readable description of the defect.
    pub message: String,
    /// Optional 1-based text span locating the offending token or item.
    pub span: Option<TextSpan>,
    /// Optional pre-extracted source line for standalone formatting.
    pub source_line: Option<String>,
    /// Optional actionable remediation hint shown on a `= help:` line.
    pub help: Option<String>,
}

impl TextDiagnostic {
    /// Constructs an error diagnostic with code and message.
    #[must_use]
    pub fn error(code: impl Into<String>, message: impl Into<String>) -> Self {
        Self {
            severity: Severity::Error,
            code: code.into(),
            message: message.into(),
            span: None,
            source_line: None,
            help: None,
        }
    }

    /// Constructs a warning diagnostic with code and message.
    #[must_use]
    pub fn warning(code: impl Into<String>, message: impl Into<String>) -> Self {
        Self {
            severity: Severity::Warning,
            code: code.into(),
            message: message.into(),
            span: None,
            source_line: None,
            help: None,
        }
    }

    /// Constructs an info diagnostic with code and message.
    #[must_use]
    pub fn info(code: impl Into<String>, message: impl Into<String>) -> Self {
        Self {
            severity: Severity::Info,
            code: code.into(),
            message: message.into(),
            span: None,
            source_line: None,
            help: None,
        }
    }

    /// Attaches a [`TextSpan`].
    #[must_use]
    pub fn with_span(mut self, span: TextSpan) -> Self {
        self.span = Some(span);
        self
    }

    /// Attaches an optional [`TextSpan`].
    #[must_use]
    pub fn with_optional_span(mut self, span: Option<TextSpan>) -> Self {
        self.span = span;
        self
    }

    /// Attaches a pre-extracted source line.
    #[must_use]
    pub fn with_source_line(mut self, line: impl Into<String>) -> Self {
        self.source_line = Some(line.into());
        self
    }

    /// Attaches an optional pre-extracted source line.
    #[must_use]
    pub fn with_optional_source_line(mut self, line: Option<String>) -> Self {
        self.source_line = line;
        self
    }

    /// Attaches a remediation hint shown on a `= help:` line.
    #[must_use]
    pub fn with_help(mut self, help: impl Into<String>) -> Self {
        self.help = Some(help.into());
        self
    }

    /// Attaches an optional remediation hint.
    #[must_use]
    pub fn with_optional_help(mut self, help: Option<String>) -> Self {
        self.help = help;
        self
    }

    /// Formats the diagnostic in compiler style, including a gutter snippet
    /// and caret underline when `self.source_line` is present or `source`
    /// contains the spanned line.
    #[must_use]
    pub fn format_with_source(&self, source: Option<&str>) -> String {
        let resolved_line = self.source_line.as_deref().or_else(|| {
            let line = self.span.as_ref()?.line.filter(|&l| l >= 1)?;
            source?.lines().nth(line - 1)
        });
        render_text_diagnostic(
            self.severity,
            &self.code,
            &self.message,
            self.span.as_ref(),
            resolved_line,
            self.help.as_deref(),
        )
    }

    /// Formats the diagnostic using only its embedded [`Self::source_line`],
    /// if any.
    #[must_use]
    pub fn format(&self) -> String {
        self.format_with_source(None)
    }
}

impl fmt::Display for TextDiagnostic {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.format())
    }
}

/// Appends a compiler-style source gutter and optional caret underline to `out`
/// and returns the rendered gutter width (for aligning a following `= help:`
/// line).
///
/// Tabs in the source prefix are preserved so carets align with tab-indented
/// lines. Trailing `\r` and any content past the first `\n` are stripped.
pub fn render_source_snippet(
    out: &mut String,
    line: usize,
    column: Option<usize>,
    span_len: usize,
    source_line: &str,
) -> usize {
    let clean_src = source_line
        .split('\n')
        .next()
        .unwrap_or("")
        .trim_end_matches('\r');
    let line_str = line.to_string();
    let gutter_w = line_str.len().max(1);
    let _ = write!(out, "\n {:>gutter_w$} |", "");
    let _ = write!(out, "\n {line_str:>gutter_w$} | {clean_src}");
    if let Some(col) = column.filter(|&c| c >= 1) {
        let target_offset = col - 1;
        let mut prefix = String::new();
        let mut taken = 0usize;
        for ch in clean_src.chars().take(target_offset) {
            prefix.push(if ch == '\t' { '\t' } else { ' ' });
            taken += 1;
        }
        for _ in taken..target_offset {
            prefix.push(' ');
        }
        let carets = "^".repeat(span_len.max(1));
        let _ = write!(out, "\n {:>gutter_w$} | {prefix}{carets}", "");
    }
    gutter_w
}

/// Renders a code-bearing diagnostic in compiler style (`severity[code]: msg`,
/// optional `-->` location, optional source gutter + carets, optional `= help:`).
#[must_use]
pub fn render_text_diagnostic(
    severity: Severity,
    code: &str,
    message: &str,
    span: Option<&TextSpan>,
    source_line: Option<&str>,
    help: Option<&str>,
) -> String {
    let mut out = format!("{severity}[{code}]: {message}");
    let mut rendered_gutter = None;

    if let Some(span) = span {
        if span.file.is_some() || span.line.is_some() {
            let _ = write!(out, "\n  --> {span}");
        }
        if let (Some(line), Some(src)) = (span.line.filter(|&l| l >= 1), source_line) {
            rendered_gutter = Some(render_source_snippet(
                &mut out,
                line,
                span.column,
                span.len,
                src,
            ));
        }
    }

    if let Some(help) = help {
        match rendered_gutter {
            Some(w) => {
                let _ = write!(out, "\n {:>w$} = help: {help}", "");
            }
            None => {
                let _ = write!(out, "\n  = help: {help}");
            }
        }
    }

    out
}

/// Aggregated multi-diagnostic report returned by parsers and validators.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct TextReport {
    /// Collected diagnostics in emission order.
    pub diagnostics: Vec<TextDiagnostic>,
}

impl TextReport {
    /// Creates an empty report.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Appends one diagnostic.
    pub fn push(&mut self, diagnostic: TextDiagnostic) {
        self.diagnostics.push(diagnostic);
    }

    /// Appends all diagnostics from `other`.
    pub fn extend(&mut self, other: Self) {
        self.diagnostics.extend(other.diagnostics);
    }

    /// Iterator over error diagnostics.
    pub fn errors(&self) -> impl Iterator<Item = &TextDiagnostic> {
        self.diagnostics
            .iter()
            .filter(|d| d.severity == Severity::Error)
    }

    /// Iterator over warning diagnostics.
    pub fn warnings(&self) -> impl Iterator<Item = &TextDiagnostic> {
        self.diagnostics
            .iter()
            .filter(|d| d.severity == Severity::Warning)
    }

    /// Number of error diagnostics.
    #[must_use]
    pub fn error_count(&self) -> usize {
        self.errors().count()
    }

    /// Number of warning diagnostics.
    #[must_use]
    pub fn warning_count(&self) -> usize {
        self.warnings().count()
    }

    /// Whether this report contains at least one error.
    #[must_use]
    pub fn has_errors(&self) -> bool {
        self.diagnostics
            .iter()
            .any(|d| d.severity == Severity::Error)
    }

    /// Whether this report contains zero errors.
    #[must_use]
    pub fn is_ok(&self) -> bool {
        !self.has_errors()
    }

    /// Whether this report passes under `strict` mode (warnings also fail when
    /// `strict` is `true`).
    #[must_use]
    pub fn is_ok_strict(&self, strict: bool) -> bool {
        self.error_count() == 0 && (!strict || self.warning_count() == 0)
    }

    /// Formats every diagnostic in emission order separated by blank lines,
    /// attaching source caret snippets when `source` is provided.
    #[must_use]
    pub fn format_with_source(&self, source: Option<&str>) -> String {
        self.diagnostics
            .iter()
            .map(|d| d.format_with_source(source))
            .collect::<Vec<_>>()
            .join("\n\n")
    }
}

impl fmt::Display for TextReport {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.format_with_source(None))
    }
}
