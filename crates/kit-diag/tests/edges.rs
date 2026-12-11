//! String escapes, `\u` escapes and surrogate pairs, and strict decoding
//! of unknown fields and malformed enums.

use kit_diag::{DecodeErrorKind, FileId, SyntaxErrorKind, decode, decode_lenient, parse};
use serde::Deserialize;

fn string(json: &str) -> String {
    parse(FileId::SYNTHETIC, json)
        .expect("valid")
        .as_str()
        .expect("a string")
        .to_owned()
}

fn syntax(json: &str) -> (SyntaxErrorKind, usize) {
    let e = parse(FileId::SYNTHETIC, json).expect_err("invalid");
    (e.kind, e.span.start)
}

#[test]
fn every_short_escape_decodes() {
    assert_eq!(
        string(r#""\" \\ \/ \b \f \n \r \t""#),
        "\" \\ / \u{8} \u{c} \n \r \t"
    );
}

#[test]
fn unicode_escapes_decode_in_either_case_and_pair_surrogates() {
    assert_eq!(string(r#""\u0041\u00e9\u00E9""#), "A\u{e9}\u{e9}");
    assert_eq!(string(r#""\ud83d\ude00""#), "\u{1F600}");
    assert_eq!(string(r#""\uFFFF""#), "\u{FFFF}");
    // The last high and the last low surrogate still pair.
    assert_eq!(string(r#""\udbff\udfff""#), "\u{10FFFF}");
    assert_eq!(string(r#""\ud800\udc00""#), "\u{10000}");
}

#[test]
fn bad_unicode_escapes_are_located_at_the_bad_digit() {
    use SyntaxErrorKind::InvalidUnicodeEscape as Bad;
    // A non-hex digit, at its own byte.
    assert_eq!(syntax(r#""\u00zz""#), (Bad, 5));
    assert_eq!(syntax(r#""\u12""#), (Bad, 5));
    assert_eq!(syntax(r#""\u12"#), (Bad, 5));
    // A high surrogate needs a `\u` low surrogate right after it.
    assert_eq!(syntax(r#""\ud83d""#), (Bad, 7));
    assert_eq!(syntax(r#""\ud83dx""#), (Bad, 7));
    assert_eq!(syntax(r#""\ud83d\u0041""#), (Bad, 13));
    assert_eq!(syntax(r#""\ud83d\uzzzz""#), (Bad, 9));
    // Both the backslash and the `u` must follow.
    assert_eq!(syntax(r#""\ud83d\n""#), (Bad, 7));
    assert_eq!(syntax(r#""\ud83dxudc00""#), (Bad, 7));
    // A low surrogate alone is not a character.
    assert_eq!(syntax(r#""\udc00""#), (Bad, 7));
}

#[derive(Debug, Deserialize, PartialEq)]
struct Loose {
    speed: u8,
    #[serde(default)]
    inner: Option<Inner>,
    #[serde(default)]
    mode: Option<Mode>,
}

#[derive(Debug, Deserialize, PartialEq)]
struct Inner {
    colour: u8,
}

#[derive(Debug, Deserialize, PartialEq)]
#[serde(rename_all = "snake_case")]
enum Mode {
    Fast,
    Slow { factor: u8 },
}

fn node(text: &str) -> kit_diag::JsonNode {
    parse(FileId::SYNTHETIC, text).expect("valid json")
}

#[test]
fn an_unknown_field_of_a_struct_that_allows_them_names_its_fields_when_strict() {
    let err = decode::<Loose>(&node(r#"{"speed": 1, "sped": 2}"#)).expect_err("strict");
    assert!(
        matches!(
            &err.kind,
            DecodeErrorKind::UnknownField { field, expected }
                if field == "sped" && *expected == ["speed", "inner", "mode"]
        ),
        "{err:?}"
    );
    assert_eq!(err.suggestion(), Some("speed"));

    let err = decode::<Loose>(&node(r#"{"speed": 1, "inner": {"color": 2}}"#)).expect_err("nested");
    assert_eq!(err.pointer.to_string(), "/inner/color");
    assert_eq!(err.suggestion(), Some("colour"));

    let err = decode::<Loose>(&node(r#"{"speed": 1, "mode": {"slow": {"fctor": 2}}}"#))
        .expect_err("struct variant");
    assert_eq!(err.pointer.to_string(), "/mode/slow/fctor");
    assert_eq!(err.suggestion(), Some("factor"));
}

#[test]
fn lenient_decoding_still_skips_unknown_fields_of_struct_variants() {
    let (value, skipped) = decode_lenient::<Loose>(&node(
        r#"{"speed": 1, "mode": {"slow": {"factor": 2, "y": 0}}}"#,
    ))
    .expect("lenient");
    assert_eq!(value.mode, Some(Mode::Slow { factor: 2 }));
    let skipped: Vec<String> = skipped.iter().map(ToString::to_string).collect();
    assert_eq!(skipped, ["/mode/slow/y"]);
}

#[test]
fn a_strict_enum_takes_one_member_and_a_unit_variant_takes_no_content() {
    let err = decode::<Loose>(&node(
        r#"{"speed": 1, "mode": {"fast": null, "slow": {"factor": 2}}}"#,
    ))
    .expect_err("two members");
    assert!(
        matches!(&err.kind, DecodeErrorKind::InvalidType { expected, .. }
            if expected == "a variant name or a single-key object"),
        "{err:?}"
    );
    assert_eq!(err.pointer.to_string(), "/mode");

    let err = decode::<Loose>(&node(r#"{"speed": 1, "mode": {"fast": 1}}"#))
        .expect_err("unit variant with content");
    assert!(
        matches!(err.kind, DecodeErrorKind::InvalidType { .. }),
        "{err:?}"
    );
    assert_eq!(err.pointer.to_string(), "/mode/fast");

    let v: Loose = decode(&node(r#"{"speed": 1, "mode": {"fast": null}}"#)).expect("unit as null");
    assert_eq!(v.mode, Some(Mode::Fast));
}
