//! String escapes, `\u` escapes and surrogate pairs, strict decoding of
//! unknown fields and malformed enums, and which serde shapes keep the
//! decoder's strictness.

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
fn displayed_decode_errors_keep_the_reason_and_the_escaped_pointer() {
    let input = node(r#"{"speed": 1, "inner": {"a/b~c": 2}}"#);
    let error = decode::<Loose>(&input).expect_err("unknown nested key");
    assert_eq!(error.kind.to_string(), "unknown field `a/b~c`");
    assert_eq!(
        error.to_string(),
        "unknown field `a/b~c` at `/inner/a~1b~0c`"
    );
}

#[test]
fn explicit_null_decodes_as_an_absent_option_in_both_modes() {
    let absent = node(r#"{"speed": 1, "inner": null, "mode": null}"#);
    let value = decode::<Loose>(&absent).expect("strict");
    assert_eq!(value.inner, None);
    assert_eq!(value.mode, None);
    let (lenient, skipped) = decode_lenient::<Loose>(&absent).expect("lenient");
    assert_eq!(lenient, value);
    assert!(skipped.is_empty());
    assert_eq!(decode::<Option<u8>>(&node("0")).unwrap(), Some(0));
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

#[derive(Debug, Deserialize, PartialEq)]
#[serde(tag = "t", content = "c", rename_all = "snake_case")]
enum Adjacent {
    Slow { factor: u8 },
}

#[derive(Debug, Deserialize, PartialEq)]
#[serde(tag = "kind", rename_all = "snake_case")]
enum Internal {
    Slow { factor: u8 },
}

#[derive(Debug, Deserialize, PartialEq)]
#[serde(untagged)]
enum Untagged {
    Slow { factor: u8 },
}

#[derive(Debug, Deserialize, PartialEq)]
struct Flat {
    speed: u8,
    #[serde(flatten)]
    inner: FlatInner,
}

#[derive(Debug, Deserialize, PartialEq)]
struct FlatInner {
    factor: u8,
}

fn pointers(skipped: &[kit_diag::JsonPointer]) -> Vec<String> {
    skipped.iter().map(ToString::to_string).collect()
}

#[test]
fn struct_variants_read_by_this_decoder_refuse_or_report_unknown_fields() {
    // Externally tagged: refused when strict, reported when lenient.
    let text = r#"{"speed": 1, "mode": {"slow": {"factor": 2, "y": 0}}}"#;
    let err = decode::<Loose>(&node(text)).expect_err("strict");
    assert_eq!(err.pointer.to_string(), "/mode/slow/y");
    let (_, skipped) = decode_lenient::<Loose>(&node(text)).expect("lenient");
    assert_eq!(pointers(&skipped), ["/mode/slow/y"]);

    // Adjacently tagged with the tag first: serde hands the content to
    // this decoder, so the same holds.
    let text = r#"{"t": "slow", "c": {"factor": 2, "y": 0}}"#;
    let err = decode::<Adjacent>(&node(text)).expect_err("strict");
    assert!(
        matches!(&err.kind, DecodeErrorKind::UnknownField { field, .. } if field == "y"),
        "{err:?}"
    );
    assert_eq!(err.pointer.to_string(), "/c/y");
    let (value, skipped) = decode_lenient::<Adjacent>(&node(text)).expect("lenient");
    assert_eq!(value, Adjacent::Slow { factor: 2 });
    assert_eq!(pointers(&skipped), ["/c/y"]);
}

/// The documented limit (`DESIGN.md`, decoding): serde buffers these shapes
/// into its own content type and replays them without this decoder, so an
/// unknown field is dropped in either mode, unreported, and a type error
/// loses its location. Kit-facing types must not use them; this test fails
/// if serde ever starts handing them to the decoder, so the docs can change.
#[test]
fn buffered_serde_shapes_drop_unknown_fields_in_either_mode() {
    fn silent<T: serde::de::DeserializeOwned + PartialEq + std::fmt::Debug>(text: &str, want: &T) {
        assert_eq!(&decode::<T>(&node(text)).expect("strict"), want, "{text}");
        let (value, skipped) = decode_lenient::<T>(&node(text)).expect("lenient");
        assert_eq!(&value, want, "{text}");
        assert!(skipped.is_empty(), "{text}: {skipped:?}");
    }
    silent(
        r#"{"kind": "slow", "factor": 2, "y": 0}"#,
        &Internal::Slow { factor: 2 },
    );
    silent(r#"{"factor": 2, "y": 0}"#, &Untagged::Slow { factor: 2 });
    silent(
        r#"{"c": {"factor": 2, "y": 0}, "t": "slow"}"#,
        &Adjacent::Slow { factor: 2 },
    );
    silent(
        r#"{"speed": 1, "factor": 2, "y": 0}"#,
        &Flat {
            speed: 1,
            inner: FlatInner { factor: 2 },
        },
    );

    let err = decode::<Internal>(&node(r#"{"kind": "slow", "factor": "x"}"#)).expect_err("type");
    assert!(
        matches!(err.kind, DecodeErrorKind::InvalidType { .. }),
        "{err:?}"
    );
    assert_eq!(err.pointer.to_string(), "", "the location is lost");
}
