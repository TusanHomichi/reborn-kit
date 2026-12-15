//! Parser syntax diagnostics, object boundaries, escape boundaries and
//! number token behavior through the public API.

use kit_diag::{
    Diagnostic, FileId, JsonPointer, Location, MAX_DEPTH, SourceMap, Span, SyntaxError,
    SyntaxErrorKind, line_col, parse,
};

fn valid(text: &str) -> kit_diag::JsonNode {
    parse(FileId::SYNTHETIC, text).expect("valid JSON")
}

fn invalid(text: &str) -> SyntaxError {
    parse(FileId::SYNTHETIC, text).expect_err("invalid JSON")
}

#[test]
fn syntax_errors_display_every_reason() {
    let duplicate = r#"{"bad key": 1, "bad key": 2}"#;
    for (text, message) in [
        ("", "unexpected end of input"),
        ("@", "unexpected character '@'"),
        ("{} x", "trailing characters after value"),
        (r#""\q""#, "invalid escape"),
        (r#""\u12""#, r"invalid \u escape"),
        ("\"a\nb\"", "control character inside string"),
        ("01", "invalid number"),
        ("1e309", "number out of range"),
        (duplicate, "duplicate key \"bad key\""),
    ] {
        assert_eq!(invalid(text).to_string(), message, "{text:?}");
    }

    let deep = "[".repeat(MAX_DEPTH + 1);
    assert_eq!(
        invalid(&deep).to_string(),
        format!("nesting deeper than {MAX_DEPTH}")
    );

    let mut sources = SourceMap::new();
    let (_, not_utf8) = sources
        .parse("mem", "bad.json", vec![0xff])
        .expect_err("not UTF-8");
    assert_eq!(not_utf8.to_string(), "file is not UTF-8");
}

#[test]
fn error_spans_cover_one_utf8_character_and_end_of_input_is_empty() {
    for (text, kind, bad) in [
        ("@", SyntaxErrorKind::UnexpectedChar('@'), "@"),
        ("é", SyntaxErrorKind::UnexpectedChar('é'), "é"),
        ("0é", SyntaxErrorKind::TrailingCharacters, "é"),
        ("\"a\tb\"", SyntaxErrorKind::ControlCharacterInString, "\t"),
        (r#""\u00é""#, SyntaxErrorKind::InvalidUnicodeEscape, "é"),
    ] {
        let error = invalid(text);
        assert_eq!(error.kind, kind, "{text:?}");
        assert_eq!(
            error.span,
            Span::new(error.span.start, error.span.start + bad.len()),
            "{text:?}"
        );
        assert_eq!(
            text.get(error.span.start..error.span.end),
            Some(bad),
            "{text:?}"
        );
    }

    for text in ["", "[", "\"unterminated", "\"\\"] {
        let error = invalid(text);
        assert_eq!(error.kind, SyntaxErrorKind::UnexpectedEnd, "{text:?}");
        assert_eq!(error.span, Span::new(text.len(), text.len()), "{text:?}");
    }

    let text = "{\n  \"é\": @\n}";
    let error = invalid(text);
    assert_eq!(error.kind, SyntaxErrorKind::UnexpectedChar('@'));
    assert_eq!(error.span, Span::new(10, 11));
    assert_eq!(line_col(text, error.span.start), (2, 8));

    let mut sources = SourceMap::new();
    let (file, source_error) = sources
        .parse("pack", "a.json", text.as_bytes().to_vec())
        .expect_err("syntax");
    assert_eq!(source_error.kind, error.kind);
    assert_eq!(source_error.span, error.span);
    let diagnostic = Diagnostic::error(
        error.to_string(),
        Some(Location {
            file,
            span: error.span,
            pointer: JsonPointer::root(),
        }),
    );
    assert_eq!(
        diagnostic.render(&sources),
        "error: unexpected character '@'\n  --> pack/a.json:2:8"
    );
}

#[test]
fn invalid_escape_spans_mark_the_escape_character() {
    for (text, bad) in [(r#""\q""#, "q"), (r#""\q"#, "q"), (r#""\é""#, "é")] {
        let error = invalid(text);
        assert_eq!(error.kind, SyntaxErrorKind::InvalidEscape, "{text:?}");
        assert_eq!(error.span, Span::new(2, 2 + bad.len()), "{text:?}");
        assert_eq!(
            text.get(error.span.start..error.span.end),
            Some(bad),
            "{text:?}"
        );
    }
}

#[test]
fn unicode_escape_boundaries_accept_scalars_and_reject_lone_surrogates() {
    for (text, want) in [
        (r#""\u0000""#, "\u{0}"),
        (r#""\ud7ff\ue000""#, "\u{d7ff}\u{e000}"),
    ] {
        assert_eq!(valid(text).as_str(), Some(want), "{text}");
    }
    for text in [r#""\udfff""#, r#""\ud800\udbff""#, r#""\ud800\ue000""#] {
        let error = invalid(text);
        assert_eq!(error.kind, SyntaxErrorKind::InvalidUnicodeEscape, "{text}");
    }
}

#[test]
fn object_duplicates_are_caught_before_and_after_key_indexing() {
    let mut members: Vec<String> = (0..16).map(|i| format!("\"k{i}\": {i}")).collect();
    let unique16 = format!("{{{}}}", members.join(","));
    assert!(valid(&unique16).as_object().is_some());

    // A duplicate as the 17th key is still found by the linear scan.
    let before_index = format!("{{{},\"k0\": 0}}", members.join(","));
    let error = invalid(&before_index);
    let SyntaxErrorKind::DuplicateKey { key, first } = error.kind else {
        panic!("expected duplicate key: {error:?}");
    };
    assert_eq!(key, "k0");
    assert_eq!(&before_index[first.start..first.end], "\"k0\"");
    assert_eq!(&before_index[error.span.start..error.span.end], "\"k0\"");

    // The 17th unique key may be spelled with an escape; the index stores
    // the decoded key but retains the first spelling's span.
    members.push(r#""\u006b16": 16"#.to_owned());
    let seventeen = members.join(",");
    let text = format!("{{{seventeen}}}");
    let node = valid(&text);
    let member = node.member("k16").expect("escaped key decodes");
    assert_eq!(
        &text[member.key_origin.span.start..member.key_origin.span.end],
        r#""\u006b16""#
    );

    for (key, duplicate, first_text, new_text) in [
        ("k0", "\"k0\": 0", "\"k0\"", "\"k0\""),
        ("k16", "\"k16\": 0", r#""\u006b16""#, "\"k16\""),
    ] {
        let text = format!("{{{seventeen},{duplicate}}}");
        let error = invalid(&text);
        let SyntaxErrorKind::DuplicateKey { key: found, first } = error.kind else {
            panic!("expected duplicate key: {error:?}");
        };
        assert_eq!(found, key);
        assert_eq!(&text[first.start..first.end], first_text);
        assert_eq!(&text[error.span.start..error.span.end], new_text);
    }
}

#[test]
fn nested_objects_accept_max_depth_and_refuse_one_more_at_the_brace() {
    let ok = format!("{}0{}", "{\"a\":".repeat(MAX_DEPTH), "}".repeat(MAX_DEPTH));
    assert_eq!(valid(&ok).kind_name(), "object");

    let too_deep = format!(
        "{}0{}",
        "{\"a\":".repeat(MAX_DEPTH + 1),
        "}".repeat(MAX_DEPTH + 1)
    );
    let error = invalid(&too_deep);
    assert_eq!(error.kind, SyntaxErrorKind::TooDeep);
    let start = MAX_DEPTH * 5;
    assert_eq!(error.span, Span::new(start, start + 1));
    assert_eq!(too_deep.get(start..start + 1), Some("{"));
}

#[test]
fn signed_exponents_and_number_boundaries_follow_token_rules() {
    for (text, want) in [
        ("1e+2", 100.0),
        ("25e-2", 0.25),
        ("-2.5E-1", -0.25),
        ("1.5E+2", 150.0),
    ] {
        let value = valid(text).to_value();
        assert!(value.is_f64(), "{text}");
        assert_eq!(value.as_f64(), Some(want), "{text}");
    }

    let min = valid("-9223372036854775808").to_value();
    assert_eq!(min.as_i64(), Some(i64::MIN));
    let above_i64 = valid("9223372036854775808").to_value();
    assert_eq!(above_i64.as_u64(), Some(9_223_372_036_854_775_808));
    assert_eq!(above_i64.as_i64(), None);

    for (text, kind, span) in [
        ("-", SyntaxErrorKind::InvalidNumber, "-"),
        ("01", SyntaxErrorKind::InvalidNumber, "01"),
        ("1.", SyntaxErrorKind::InvalidNumber, "1."),
        ("1e+", SyntaxErrorKind::InvalidNumber, "1e+"),
        ("1e-", SyntaxErrorKind::InvalidNumber, "1e-"),
        (
            "-9223372036854775809",
            SyntaxErrorKind::NumberOutOfRange,
            "-9223372036854775809",
        ),
        (
            "18446744073709551616",
            SyntaxErrorKind::NumberOutOfRange,
            "18446744073709551616",
        ),
        ("1e309", SyntaxErrorKind::NumberOutOfRange, "1e309"),
        ("-1E+309", SyntaxErrorKind::NumberOutOfRange, "-1E+309"),
    ] {
        let error = invalid(text);
        assert_eq!(error.kind, kind, "{text}");
        assert_eq!(&text[error.span.start..error.span.end], span, "{text}");
        assert_eq!(error.span, Span::new(0, text.len()), "{text}");
    }
}

#[test]
fn not_utf8_points_to_the_first_bad_byte_after_the_bom() {
    let mut sources = SourceMap::new();
    for (prefix, invalid, line, column) in [
        ("", &[0xff][..], 1, 1),
        ("{\n  \"café\": \"", &[0xc3, b'x', b'"'][..], 2, 12),
        ("[\r\n  \"🐈", &[0xf0, 0x9f][..], 2, 5),
        ("null\n", &[0x80, b'\n'][..], 2, 1),
    ] {
        for bom in [b"".as_slice(), kit_diag::UTF8_BOM] {
            let bytes = [bom, prefix.as_bytes(), invalid].concat();
            let (file, error) = sources
                .parse("pack", "bad.json", bytes)
                .expect_err("invalid encoding must be rejected before JSON parsing");
            assert_eq!(error.kind, SyntaxErrorKind::NotUtf8);
            assert_eq!(error.span, Span::new(prefix.len(), prefix.len()));
            assert_eq!(sources.file(file).unwrap().text, prefix);
            let diagnostic = Diagnostic::error(
                error.to_string(),
                Some(Location {
                    file,
                    span: error.span,
                    pointer: JsonPointer::root(),
                }),
            );
            assert_eq!(
                diagnostic.render(&sources),
                format!("error: file is not UTF-8\n  --> pack/bad.json:{line}:{column}")
            );
            sources.release_text(file);
            assert!(sources.file(file).unwrap().text.is_empty());
        }
    }
    assert_eq!(
        sources.parse_counts()[&("pack".into(), "bad.json".into())],
        8
    );
}
