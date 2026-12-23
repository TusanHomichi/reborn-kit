//! Integration tests for `kit_diag::text` (`TextSpan`, `TextDiagnostic`,
//! `TextReport`, `render_source_snippet`, `render_text_diagnostic`).

use kit_diag::text::{render_source_snippet, render_text_diagnostic};
use kit_diag::{Severity, TextDiagnostic, TextReport, TextSpan};

#[test]
fn formats_full_source_gutter_with_tabs_and_help() {
    let source = "fn main() {\n\tunknown_op 42\r\n}\n";
    let diag = TextDiagnostic::error("E001", "unknown opcode `unknown_op`")
        .with_span(TextSpan::new("scripts/intro.script", 2, 2, 10))
        .with_help("did you mean `known_op`?");

    let rendered = diag.format_with_source(Some(source));
    let expected = "\
error[E001]: unknown opcode `unknown_op`
  --> scripts/intro.script:2:2
   |
 2 | \tunknown_op 42
   | \t^^^^^^^^^^
   = help: did you mean `known_op`?";
    assert_eq!(rendered, expected);
}

#[test]
fn formats_pre_extracted_source_line_and_optional_span_variants() {
    let file_line_only = TextDiagnostic::warning("W002", "unused label")
        .with_span(TextSpan::line_only("scene.script", 12))
        .with_source_line("label_foo:\r\nignored second line")
        .with_help("remove it");
    assert_eq!(
        file_line_only.format(),
        "\
warning[W002]: unused label
  --> scene.script:12
    |
 12 | label_foo:
    = help: remove it"
    );

    let file_only = TextDiagnostic::error("E003", "missing header")
        .with_span(TextSpan::file_only("pack.json"))
        .with_help("add header");
    assert_eq!(
        file_only.format(),
        "error[E003]: missing header\n  --> pack.json\n  = help: add header"
    );

    let line_only_no_file = TextDiagnostic::info("I001", "note")
        .with_span(TextSpan::at_line(5, Some(3), 2))
        .with_source_line("ab cd");
    assert_eq!(
        line_only_no_file.format(),
        "\
info[I001]: note
  --> line 5:3
   |
 5 | ab cd
   |   ^^"
    );

    let no_span = TextDiagnostic::error("E000", "boom").with_help("try again");
    assert_eq!(
        no_span.to_string(),
        "error[E000]: boom\n  = help: try again"
    );
}

#[test]
fn guards_zero_line_column_and_out_of_range_source_lines() {
    // Directly constructed 0-based struct literal must not render bogus line 0 snippet.
    let bad_span = TextSpan {
        file: Some("a.txt".to_owned()),
        line: Some(0),
        column: Some(0),
        len: 0,
    };
    let rendered = render_text_diagnostic(
        Severity::Error,
        "E",
        "bad",
        Some(&bad_span),
        Some("line one"),
        Some("fix"),
    );
    assert_eq!(rendered, "error[E]: bad\n  --> a.txt:0:0\n  = help: fix");

    // Out-of-bounds line number in `source` omits the gutter cleanly.
    let oob = TextDiagnostic::error("E", "eof").with_span(TextSpan::new("a.txt", 99, 1, 1));
    assert_eq!(
        oob.format_with_source(Some("one\ntwo\n")),
        "error[E]: eof\n  --> a.txt:99:1"
    );

    // Column past end of source line pads with spaces.
    let mut snippet = String::new();
    let w = render_source_snippet(&mut snippet, 1, Some(6), 2, "abc");
    assert_eq!(w, 1);
    assert_eq!(snippet, "\n   |\n 1 | abc\n   |      ^^");
}

#[test]
fn report_counts_strict_mode_and_serialization() {
    let mut report = TextReport::new();
    assert!(report.is_ok());
    assert!(report.is_ok_strict(true));

    report.push(TextDiagnostic::warning("W1", "heads up"));
    assert!(report.is_ok());
    assert!(!report.is_ok_strict(true));
    assert_eq!(report.warning_count(), 1);
    assert_eq!(report.error_count(), 0);

    let mut other = TextReport::new();
    other.push(TextDiagnostic::error("E1", "failed"));
    report.extend(other);
    assert!(report.has_errors());
    assert!(!report.is_ok());
    assert_eq!(report.error_count(), 1);
    assert_eq!(
        report.to_string(),
        "warning[W1]: heads up\n\nerror[E1]: failed"
    );

    let json = serde_json::to_value(&report).expect("serializes");
    assert_eq!(json["diagnostics"][0]["severity"], "warning");
    assert_eq!(json["diagnostics"][1]["severity"], "error");
}
