//! the generated Draft 2020-12 patch schemas and the runtime parser
//! agree, checked with the independent `jsonschema` validator on generated
//! valid patches and on single mutations of them.

mod common;

use common::*;
use kit_pack::compose::{DocWire, diff_doc, doc_patch_to_wire, parse_doc_patch};
use kit_pack::error::{ErrorClass, PatchErrorKind};
use kit_pack::num::FloatPolicy;
use kit_pack::schema::{patch_schema, value_schema};
use kit_pack::testkit::generate::Rng;
use kit_pack::ty::{DocSpec, Extras, PackSpec};
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};

/// Each patch file with the single-file wire it parses as. Merged
/// directories are schema-checked one file at a time.
fn files(wire: &DocWire) -> Vec<(Value, DocWire)> {
    match wire {
        DocWire::File(v) => vec![(v.clone(), wire.clone())],
        DocWire::Dir(fs) => fs.values().map(|v| (v.clone(), single(wire, v))).collect(),
    }
}

fn single(like: &DocWire, v: &Value) -> DocWire {
    match like {
        DocWire::File(_) => DocWire::File(v.clone()),
        DocWire::Dir(_) => DocWire::Dir(BTreeMap::from([("p.json".to_owned(), v.clone())])),
    }
}

#[derive(Default, Debug)]
struct Tally {
    valid: usize,
    invalid: usize,
    gaps: BTreeMap<String, usize>,
}

fn compare(
    doc: &DocSpec,
    validator: &jsonschema::Validator,
    caps: &BTreeSet<String>,
    json: &Value,
    wire: &DocWire,
    tally: &mut Tally,
) {
    let runtime = parse_doc_patch(doc, wire, caps).map_err(|e| e.kind);
    let schema_ok = validator.is_valid(json);
    match (&runtime, schema_ok) {
        (Ok(_), true) => tally.valid += 1,
        (Err(_), false) => tally.invalid += 1,
        (Err(kind), true) => {
            assert_eq!(
                kind.class(),
                ErrorClass::ShapeGap,
                "schema accepts, runtime rejects with a non-gap error {kind:?}:\n{json}"
            );
            *tally.gaps.entry(gap_name(kind)).or_default() += 1;
        }
        (Ok(_), false) => {
            let err = validator.iter_errors(json).next().map(|e| e.to_string());
            panic!("runtime accepts, schema rejects ({err:?}):\n{json}");
        }
    }
}

fn gap_name(kind: &PatchErrorKind) -> String {
    let s = format!("{kind:?}");
    s.split(['(', ' ', '{'])
        .next()
        .unwrap_or_default()
        .to_owned()
}

fn run_equivalence(floats: FloatPolicy, seeds: u64) -> (Tally, Tally) {
    let spec: PackSpec = spec(floats);
    let mut valid_tally = Tally::default();
    let mut mutant_tally = Tally::default();
    let cap_sets = [caps(false), caps(true)];
    let validators: Vec<BTreeMap<&String, jsonschema::Validator>> = cap_sets
        .iter()
        .map(|c| {
            spec.docs
                .iter()
                .map(|(name, doc)| {
                    let schema = patch_schema(doc, c);
                    jsonschema::meta::validate(&schema)
                        .expect("generated schema is valid Draft 2020-12");
                    (
                        name,
                        jsonschema::draft202012::new(&schema).expect("schema compiles"),
                    )
                })
                .collect()
        })
        .collect();
    for seed in 0..seeds {
        let gen_caps = &cap_sets[usize::from(seed % 2 == 1)];
        let mut g = seeded(seed, floats, gen_caps);
        let base = gen_pack(&spec, &mut g);
        let x = mutate_pack(&spec, &base, &mut g);
        let mut rng = Rng::new(seed.wrapping_mul(31));
        for (name, doc) in &spec.docs {
            let Some(p) = diff_doc(doc, &base.docs[name], &x.docs[name], gen_caps).expect("diff")
            else {
                continue;
            };
            let wire = doc_patch_to_wire(doc, &p);
            for (json, one) in files(&wire) {
                for (c, v) in cap_sets.iter().zip(&validators) {
                    // A mod holding at least the generator's capabilities
                    // must accept the patch; one holding fewer is a
                    // capability-gating cross-check under the same rule.
                    let tally = if gen_caps.is_subset(c) {
                        &mut valid_tally
                    } else {
                        &mut mutant_tally
                    };
                    compare(doc, &v[name], c, &json, &one, tally);
                }
                for _ in 0..6 {
                    let mut m = json.clone();
                    mutate_json(&mut m, &mut rng, 0);
                    let mw = single(&one, &m);
                    for (c, v) in cap_sets.iter().zip(&validators) {
                        compare(doc, &v[name], c, &m, &mw, &mut mutant_tally);
                    }
                }
            }
        }
    }
    (valid_tally, mutant_tally)
}

#[test]
fn runtime_parser_and_json_schema_agree() {
    for floats in [FloatPolicy::Disallow, lenient()] {
        let (valid, mutants) = run_equivalence(floats, 600);
        println!("{floats:?}: generated {valid:?}");
        println!("{floats:?}: mutants {mutants:?}");
        assert!(valid.valid > 1000 && valid.invalid == 0, "{valid:?}");
        assert!(
            mutants.valid > 1000 && mutants.invalid > 5000,
            "{mutants:?}"
        );
        if floats == FloatPolicy::Disallow {
            assert!(
                mutants.gaps.get("IntegralFloat").copied().unwrap_or(0) > 0,
                "strict integral-float gap observed"
            );
        } else {
            assert!(
                !mutants.gaps.contains_key("IntegralFloat"),
                "lenient policy has no integral-float gap"
            );
        }
    }
}

#[test]
fn base_documents_validate_against_their_value_schemas() {
    for floats in [FloatPolicy::Disallow, lenient()] {
        let spec = spec(floats);
        let validators: BTreeMap<&String, jsonschema::Validator> = spec
            .docs
            .iter()
            .map(|(n, d)| {
                (
                    n,
                    jsonschema::draft202012::new(&value_schema(d)).expect("compiles"),
                )
            })
            .collect();
        for seed in 0..300 {
            let c = caps(false);
            let pack = gen_pack(&spec, &mut seeded(seed, floats, &c));
            for (name, w) in wire(&spec, &pack) {
                let values = match w {
                    DocWire::File(v) => vec![v],
                    DocWire::Dir(fs) => fs.into_values().collect(),
                };
                for v in values {
                    assert!(validators[&name].is_valid(&v), "{name}: {v}");
                }
            }
        }
    }
}

/// The documented number probes, verdict by verdict.
#[test]
fn number_probes() {
    let mut rows = Vec::new();
    for floats in [FloatPolicy::Disallow, lenient()] {
        let spec = spec(floats);
        let doc = &spec.docs["monsters"];
        let none = BTreeSet::new();
        let validator = jsonschema::draft202012::new(&patch_schema(doc, &none)).expect("compiles");
        for (field, text) in [
            ("atk", "10"),
            ("atk", "10.0"),
            ("atk", "1e2"),
            ("atk", "-0"),
            ("atk", "-0.0"),
            ("atk", "0.5"),
            ("atk", "1000"),
            ("atk", "9007199254740993"),
            ("atk", "18446744073709551615"),
            ("atk", "\"10\""),
            ("atk", "null"),
            ("rating", "9"),
            ("rating", "9.0"),
            ("rating", "10"),
            ("rating", "null"),
        ] {
            // Probes go through the kit's own parser, as every pack file does.
            let target: Value = kit_pack::fuzz::json(text.as_bytes()).expect("probe");
            let v = if field == "atk" {
                json!({ "monsters": { "slime": { "stats": { "atk": target } } } })
            } else {
                json!({ "monsters": { "slime": { "rating": target } } })
            };
            let runtime =
                parse_doc_patch(doc, &DocWire::File(v.clone()), &none).map_err(|e| e.kind);
            let schema = validator.is_valid(&v);
            rows.push(format!(
                "{floats:?} {field}={text}: runtime={:?} schema={schema}",
                runtime.as_ref().map(|_| "ok")
            ));
            // The kit's parser reads `-0` as integer zero (no fraction or
            // exponent), so only spellings with one are integral floats.
            let expect_gap =
                floats == FloatPolicy::Disallow && matches!(text, "10.0" | "1e2" | "-0.0" | "9.0");
            if expect_gap {
                assert_eq!(runtime, Err(PatchErrorKind::IntegralFloat), "{text}");
                assert!(
                    schema,
                    "{text}: JSON Schema `integer` accepts integral floats"
                );
            } else {
                assert_eq!(runtime.is_ok(), schema, "{floats:?} {field}={text}");
            }
        }
    }
    println!("{}", rows.join("\n"));
}

/// Every `ShapeGap` kind, provoked directly: the generated schema accepts
/// the input and the runtime rejects it with exactly that kind.
#[test]
fn every_gap_kind_is_a_real_gap() {
    use kit_pack::compose::decode_doc;
    let spec = spec(FloatPolicy::Disallow);
    let none = BTreeSet::new();
    let slime = |body: Value| json!({ "monsters": { "slime": body } });
    let row = json!({"name": "X", "price": 1});
    let patches = [
        (
            "monsters",
            slime(json!({"stats": {"atk": 1.0}})),
            PatchErrorKind::IntegralFloat,
        ),
        (
            "items",
            json!({"$replace": [{"id": 1, "name": "A", "price": 1}, {"id": 1, "name": "B", "price": 2}]}),
            PatchErrorKind::DuplicateKey,
        ),
        (
            "monsters",
            slime(json!({"phases": {"$replace": [{"index": 1, "hp_pct": 5}]}})),
            PatchErrorKind::DenseKeyMismatch,
        ),
        (
            "monsters",
            slime(json!({"tags": {"$add": ["x"], "$remove": ["x"]}})),
            PatchErrorKind::AddRemoveOverlap,
        ),
        (
            "monsters",
            slime(json!({"arena": {"cells": [[0, 0, 1], [0, 0, 2]]}})),
            PatchErrorKind::DuplicateCell,
        ),
        (
            "items",
            json!({"7": {"price": 1}, "$delete": [7]}),
            PatchErrorKind::EditAndDelete,
        ),
        (
            "items",
            json!({"7": {"price": 1}, "$add": {"7": row}}),
            PatchErrorKind::EditAndAdd,
        ),
        (
            "items",
            json!({"$add": {"7": row}, "$delete": [7]}),
            PatchErrorKind::AddAndDelete,
        ),
    ];
    for (name, patch, kind) in patches {
        let doc = &spec.docs[name];
        let validator = jsonschema::draft202012::new(&patch_schema(doc, &none)).expect("compiles");
        assert!(
            validator.is_valid(&patch),
            "schema accepts {kind:?}: {patch}"
        );
        let err = parse_doc_patch(doc, &DocWire::File(patch), &none).unwrap_err();
        assert_eq!(err.kind, kind);
        assert_eq!(kind.class(), ErrorClass::ShapeGap);
    }
    // A repeated member collapses to its last value in any `Value`, so the
    // schema sees one member; the kit's parser rejects the bytes.
    let doc = &spec.docs["monsters"];
    let text = r#"{"monsters": {"slime": {"stats": {"atk": 1, "atk": 2}}}}"#;
    let collapsed: Value = serde_json::from_str(text).expect("last one wins");
    let validator = jsonschema::draft202012::new(&patch_schema(doc, &none)).expect("compiles");
    assert!(validator.is_valid(&collapsed));
    let err = kit_pack::fuzz::patch_bytes(doc, &none, text.as_bytes()).unwrap_err();
    assert_eq!(err.kind, PatchErrorKind::DuplicateMember("atk".to_owned()));
    assert_eq!(err.kind.class(), ErrorClass::ShapeGap);
    // Cross-file duplicates exist only in base data: each file validates.
    let doc = &spec.docs["dialogue"];
    let line = json!({"speaker": "a", "lines": ["b"]});
    let files = BTreeMap::from([
        ("a.json".to_owned(), json!({ "hi": line })),
        ("b.json".to_owned(), json!({ "hi": line })),
    ]);
    let validator = jsonschema::draft202012::new(&value_schema(doc)).expect("compiles");
    assert!(files.values().all(|f| validator.is_valid(f)));
    let err = decode_doc(doc, &DocWire::Dir(files)).unwrap_err();
    assert!(
        matches!(err.kind, PatchErrorKind::DuplicateKeyAcrossFiles(_)),
        "{err:?}"
    );
    assert_eq!(err.kind.class(), ErrorClass::ShapeGap);
}

/// Issue #1: a string's character set is checked alike by the decoder and
/// by the generated pattern, through the characters a regex class treats
/// specially, set elements included, and generated values keep to it.
#[test]
fn a_charset_is_read_alike_by_the_decoder_and_the_schema() {
    use kit_pack::ty::{Charset, FieldDef, Layout, StructTy, Ty};
    let charset = Charset::ranges(['a'..='f', '0'..='3'])
        .with_chars("]\\-^[ \u{7}")
        .with_ranges(['\u{e9}'..='\u{ea}', '\u{1F600}'..='\u{1F601}']);
    let text = || Ty::Str {
        max_chars: 8,
        charset: Some(charset.clone()),
    };
    let doc = DocSpec {
        root: Ty::Struct(StructTy::of(vec![
            ("name", FieldDef::opt(text())),
            ("tags", FieldDef::opt(Ty::Set(Box::new(text())))),
        ])),
        floats: FloatPolicy::Disallow,
        layout: Layout::File,
        extras: Extras::Refuse,
    };
    let none = BTreeSet::new();
    let patch = jsonschema::draft202012::new(&patch_schema(&doc, &none)).expect("compiles");
    let value = jsonschema::draft202012::new(&value_schema(&doc)).expect("compiles");
    let samples = [
        ("", true),
        ("abc012", true),
        ("]", true),
        ("\\", true),
        ("-", true),
        ("^", true),
        ("[", true),
        ("a-f", true),
        ("\u{7}", true),
        ("\u{e9}\u{ea}", true),
        ("\u{1F600}\u{1F601}", true),
        ("g", false),
        ("4", false),
        ("A", false),
        ("\u{8}", false),
        ("\n", false),
        ("_", false),
        ("\u{eb}", false),
        ("\u{1F602}", false),
        ("abc\n", false),
        ("b", true),
        ("e", true),
    ];
    for (s, ok) in samples {
        for v in [json!({ "name": s }), json!({ "tags": { "$add": [s] } })] {
            let runtime = parse_doc_patch(&doc, &DocWire::File(v.clone()), &none);
            assert_eq!(runtime.is_ok(), ok, "decoder on {s:?}: {:?}", runtime.err());
            if !ok {
                let kind = runtime.expect_err("refused").kind;
                assert!(
                    matches!(kind, PatchErrorKind::OutsideCharset(c) if !charset.contains(c)),
                    "{kind:?}"
                );
            }
            assert_eq!(patch.is_valid(&v), ok, "patch schema on {s:?}");
        }
        assert_eq!(
            value.is_valid(&json!({ "name": s })),
            ok,
            "value schema on {s:?}"
        );
    }
    let mut rng = seeded(7, FloatPolicy::Disallow, &none);
    for _ in 0..200 {
        let v = kit_pack::wire::encode(&doc.root, &rng.node(&doc.root));
        assert!(value.is_valid(&v), "generated {v}");
        let base = kit_pack::wire::Cx {
            floats: FloatPolicy::Disallow,
            mode: kit_pack::wire::Mode::Base,
            extras: kit_pack::ty::Extras::Refuse,
        };
        let decoded = kit_pack::wire::decode(&doc.root, &v, &base);
        assert!(decoded.is_ok(), "generated {v}: {:?}", decoded.err());
    }
    for empty in [Charset::chars(""), Charset::range('b'..='a')] {
        let doc = DocSpec {
            root: Ty::Struct(StructTy::of(vec![(
                "name",
                FieldDef::opt(Ty::Str {
                    max_chars: 8,
                    charset: Some(empty),
                }),
            )])),
            floats: FloatPolicy::Disallow,
            layout: Layout::File,
            extras: Extras::Refuse,
        };
        let spec = PackSpec {
            docs: BTreeMap::from([("d".to_owned(), doc)]),
            budgets: Vec::new(),
        };
        let err = kit_pack::ty::validate_spec(&spec).expect_err("refused");
        assert_eq!(err.problem, kit_pack::ty::SpecProblem::EmptyCharset);
    }
}

/// Each character a regex class treats specially is escaped wherever it
/// lands (first, an endpoint, alone), and equal sets normalize alike.
#[test]
fn charset_patterns_escape_what_a_class_treats_specially() {
    use kit_pack::schema::charset_pattern;
    use kit_pack::ty::Charset;
    for (charset, pattern) in [
        (Charset::chars("]"), r"^[\]]*$"),
        (Charset::chars("\\"), r"^[\\]*$"),
        (Charset::chars("-"), r"^[\-]*$"),
        (Charset::chars("^"), r"^[\^]*$"),
        (Charset::chars("["), r"^[\[]*$"),
        (Charset::chars("c-a"), r"^[\-ac]*$"),
        (Charset::range('['..='^'), r"^[\[-\^]*$"),
        (Charset::ranges(['a'..='c', 'b'..='e']), r"^[a-e]*$"),
        (Charset::ranges(['a'..='e', 'b'..='c']), r"^[a-e]*$"),
        (Charset::chars("ab").with_chars("c"), r"^[a-c]*$"),
    ] {
        assert_eq!(charset_pattern(&charset), pattern);
        let regex = jsonschema::draft202012::new(&json!({"type": "string", "pattern": pattern}))
            .expect("compiles");
        for c in ['a', 'c', 'x', ']', '\\', '-', '^', '[', '_'] {
            assert_eq!(
                regex.is_valid(&json!(c.to_string())),
                charset.contains(c),
                "{pattern} on {c:?}"
            );
        }
    }
    assert_eq!(Charset::chars("ab"), Charset::range('a'..='b'));
    assert_eq!(Charset::chars("ab").as_ranges(), [('a', 'b')]);
}
