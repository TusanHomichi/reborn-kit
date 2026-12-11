//! Text keys ([`KeyTy::text`]): printable ASCII names, paths and single
//! glyphs as table keys. The grammar, its schemas and the parser agree
//! byte by byte; a text atom never joins a composite key; and such keys
//! load, patch, diff, conflict and locate like any other, with JSON
//! Pointer escaping for `/` and `~`.

mod support;

use kit_diag::SourceMap;
use kit_pack::apply::{ApplyCx, History};
use kit_pack::compose::{
    DocWire, apply_doc, decode_doc, diff_doc, doc_patch_to_wire, encode_doc, parse_doc_patch,
};
use kit_pack::constraints::Violation;
use kit_pack::content::{ContentSpec, ContentSpecError};
use kit_pack::error::{PatchErrorKind, Seg, SegRef};
use kit_pack::key::{AtomTy, Key, KeyTy};
use kit_pack::loader::{Content, LoadOptions, check, load};
use kit_pack::num::FloatPolicy;
use kit_pack::provenance::Off;
use kit_pack::report::{KitPackErrorKind, Report};
use kit_pack::source::MemorySource;
use kit_pack::testkit::generate::{Gen, Rng};
use kit_pack::testkit::infer::{infer, infer_map_table};
use kit_pack::ty::{
    DocSpec, Encoding, Extras, FieldDef, Layout, Order, PackSpec, Rows, SpecProblem, StructTy,
    TableSpec, Ty, validate_spec,
};
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};
use support::{manifest, open, overlay};

fn text_ok_by_rule(s: &str, max_len: u8) -> bool {
    !s.is_empty()
        && s.len() <= usize::from(max_len)
        && !s.starts_with('$')
        && s.bytes().all(|b| (0x20..=0x7E).contains(&b))
}

/// Every way the kit reads a text key agrees on `s`: the atom check, both
/// spellings through the parser, and both schemas through `jsonschema`.
fn agree(s: &str, max_len: u8) -> bool {
    let kt = KeyTy::text(max_len);
    let ok = AtomTy::text_ok(s, max_len);
    let value = jsonschema::draft202012::new(&kt.value_schema()).expect("compiles");
    let names = jsonschema::draft202012::new(&json!({
        "type": "object",
        "patternProperties": { kt.name_pattern(): true },
        "additionalProperties": false,
    }))
    .expect("compiles");
    let mut one = serde_json::Map::new();
    one.insert(s.to_owned(), json!(1));
    let views = [
        kt.parse_name(s).is_ok(),
        kt.parse_value(&json!(s), FloatPolicy::Disallow).is_ok(),
        kt.admits(&Key::str(s)),
        value.is_valid(&json!(s)),
        names.is_valid(&Value::Object(one)),
    ];
    assert!(
        views.iter().all(|v| *v == ok),
        "{s:?} (max {max_len}): text_ok {ok}, views {views:?}"
    );
    assert_eq!(ok, text_ok_by_rule(s, max_len), "{s:?} (max {max_len})");
    ok
}

#[test]
fn text_atoms_and_their_schemas_agree_byte_by_byte() {
    for max_len in [1, 2, 64] {
        let mut admitted = 0;
        for b in 0..=0x7F_u8 {
            let c = char::from(b);
            if agree(&c.to_string(), max_len) {
                admitted += 1;
            }
            if max_len > 1 {
                // `$` is refused only first.
                let tail = format!("a{c}");
                assert_eq!(
                    agree(&tail, max_len),
                    (0x20..=0x7E).contains(&b),
                    "{tail:?}"
                );
            }
        }
        // Printable ASCII without `$`.
        assert_eq!(admitted, 94, "max {max_len}");
        for s in ["", "é", "漢", "a\u{80}", "\u{7f}", "a\tb", "a\nb", "\u{0}"] {
            assert!(!agree(s, max_len), "{s:?}");
        }
        let n = usize::from(max_len);
        assert!(agree(&"Z".repeat(n), max_len));
        assert!(!agree(&"Z".repeat(n + 1), max_len));
        assert!(!agree(&format!("${}", "a".repeat(n - 1)), max_len));
    }
    for s in [
        "music:81:fm:0",
        "sfx:B5:0",
        "dir/sub/file.png",
        "a~b",
        "Big Sword",
        " ",
    ] {
        assert!(agree(s, 64), "{s}");
    }
}

#[test]
fn a_single_text_key_takes_colons_whole() {
    let one = KeyTy::text(1);
    for s in [":", " ", "!", "/", "~", "Z"] {
        assert_eq!(one.parse_name(s), Ok(Key::str(s)), "{s:?}");
    }
    for s in ["$", "", "ab"] {
        assert!(one.parse_name(s).is_err(), "{s:?}");
    }
    let long = KeyTy::text(64);
    for s in ["music:81:fm:0", "sfx:B5:0", "a::b", ":"] {
        let key = long.parse_name(s).expect(s);
        assert_eq!(key, Key::str(s));
        assert_eq!(key.name(), s);
        assert_eq!(key.to_json(), json!(s));
    }
    // The identifier grammar is unchanged.
    let ident = KeyTy::str(16);
    for s in ["Abc", "a/b", "a:b", "a b", "$a", ".a"] {
        assert!(ident.parse_name(s).is_err(), "{s:?}");
    }
    assert!(ident.parse_name("a_b.c9").is_ok());
}

fn one_table(key: KeyTy) -> PackSpec {
    PackSpec {
        docs: BTreeMap::from([(
            "t".into(),
            DocSpec {
                root: Ty::Table(Box::new(TableSpec {
                    name: None,
                    key,
                    encoding: Encoding::MapObject,
                    rows: Rows::Uniform(Ty::Int { min: 0, max: 9 }),
                    add: true,
                    delete: true,
                    min_rows: 0,
                    max_rows: None,
                })),
                floats: FloatPolicy::Disallow,
                layout: Layout::File,
                extras: Extras::Refuse,
            },
        )]),
        budgets: Vec::new(),
    }
}

#[test]
fn a_text_atom_never_joins_a_composite_key() {
    let text = AtomTy::Text { max_len: 8 };
    for key in [
        KeyTy(vec![text.clone(), AtomTy::Int { digits: 2 }]),
        KeyTy(vec![AtomTy::Int { digits: 2 }, text.clone()]),
        KeyTy(vec![AtomTy::Str { max_len: 4 }, text.clone()]),
        KeyTy(vec![text.clone(), text]),
        KeyTy::text(0),
    ] {
        let error = validate_spec(&one_table(key.clone())).unwrap_err();
        assert_eq!(error.problem, SpecProblem::BadKey, "{key:?}");
    }
    validate_spec(&one_table(KeyTy::text(1))).expect("a single text atom");
    validate_spec(&one_table(KeyTy(vec![
        AtomTy::Str { max_len: 4 },
        AtomTy::Int { digits: 2 },
    ])))
    .expect("composite identifier keys still work");
}

#[test]
fn generated_text_keys_cover_the_grammar() {
    let caps = BTreeSet::new();
    let mut g = Gen {
        rng: Rng::new(7),
        floats: FloatPolicy::Disallow,
        caps: &caps,
    };
    let kt = KeyTy::text(8);
    let mut seen = BTreeSet::new();
    for _ in 0..2000 {
        let key = g.key(&kt);
        assert!(kt.admits(&key), "{key:?}");
        let name = key.name();
        assert_eq!(kt.parse_name(&name), Ok(key));
        seen.extend(name.chars());
    }
    for c in ['Z', '/', '~', ':', ' ', '!', '$'] {
        assert!(seen.contains(&c), "{c:?} never generated: {seen:?}");
    }
}

#[test]
fn inference_falls_back_to_text_keys() {
    let named = json!([{"name": "Big Sword", "atk": 3}, {"name": "dir/a.png", "atk": 1}]);
    let Ty::Table(t) = infer(&[&named], FloatPolicy::Disallow) else {
        panic!("a keyed table")
    };
    assert_eq!(t.key, KeyTy::text(64));
    let ident = json!([{"name": "sword", "atk": 3}, {"name": "axe", "atk": 1}]);
    let Ty::Table(t) = infer(&[&ident], FloatPolicy::Disallow) else {
        panic!("a keyed table")
    };
    assert_eq!(t.key, KeyTy::str(64));
    let unkeyable = json!([{"name": "tab\there", "atk": 3}]);
    assert!(!matches!(
        infer(&[&unkeyable], FloatPolicy::Disallow),
        Ty::Table(_)
    ));
    let map = json!({"sfx:B5:0": {"v": 1}, "UPPER": {"v": 2}});
    let Ty::Table(t) = infer_map_table(&[&map], FloatPolicy::Disallow) else {
        panic!("a map table")
    };
    assert_eq!(t.key, KeyTy::text(64));
}

/// A game with a file table (id-keyed by path), a glyph table (map) and a
/// document referencing a glyph.
fn assets_spec() -> ContentSpec {
    let row = |fields: Vec<(&str, FieldDef)>| Rows::Uniform(Ty::Struct(StructTy::of(fields)));
    let table = |name: &str, encoding: Encoding, fields| {
        Ty::Table(Box::new(TableSpec {
            name: Some(name.into()),
            key: KeyTy::text(64),
            encoding,
            rows: row(fields),
            add: true,
            delete: true,
            min_rows: 0,
            max_rows: None,
        }))
    };
    let doc = |root| DocSpec {
        root,
        floats: FloatPolicy::Disallow,
        layout: Layout::File,
        extras: Extras::Refuse,
    };
    let files = table(
        "files",
        Encoding::KeyedArray {
            key_fields: vec!["path".into()],
            order: Order::Stable,
        },
        vec![("size", FieldDef::req(Ty::Int { min: 0, max: 999 }))],
    );
    let glyphs = table(
        "glyphs",
        Encoding::MapObject,
        vec![("width", FieldDef::req(Ty::Int { min: 0, max: 9 }))],
    );
    let font = Ty::Struct(StructTy::of(vec![(
        "cursor",
        FieldDef::req(Ty::Ref {
            table: "glyphs".into(),
            key: KeyTy::text(64),
        }),
    )]));
    let pack = PackSpec {
        docs: BTreeMap::from([
            ("files".into(), doc(files)),
            ("glyphs".into(), doc(glyphs)),
            ("font".into(), doc(font)),
        ]),
        budgets: Vec::new(),
    };
    ContentSpec::builder(pack)
        .file("files", "data/files.json")
        .file("glyphs", "data/glyphs.json")
        .file("font", "data/font.json")
        .build()
        .expect("spec")
}

fn assets_root() -> MemorySource {
    MemorySource::new("root")
        .with("mod.json", manifest("base", "base", json!({})))
        .with(
            "data/files.json",
            r#"[
  {"path": "dir/sub/file.png", "size": 1},
  {"path": "a~b", "size": 2},
  {"path": "music:81:fm:0", "size": 3},
  {"path": "Big Sword", "size": 4}
]"#,
        )
        .with(
            "data/glyphs.json",
            r#"{":": {"width": 1}, " ": {"width": 2}, "sfx:B5:0": {"width": 3}}"#,
        )
        .with("data/font.json", r#"{"cursor": ":"}"#)
}

fn mount(overlays: Vec<MemorySource>) -> (Result<Content, Report>, SourceMap) {
    let mut sources = SourceMap::new();
    let mut packs = vec![open(assets_root(), &mut sources)];
    for o in overlays {
        packs.push(open(o, &mut sources));
    }
    let refs: Vec<_> = packs.iter().collect();
    let result = load(&assets_spec(), &refs, &LoadOptions::default(), &mut sources);
    (result, sources)
}

fn file(content: &Content, doc: &str) -> Value {
    match content.value(doc) {
        Some(DocWire::File(v)) => v,
        other => panic!("{doc}: {other:?}"),
    }
}

#[test]
fn text_keys_load_patch_and_record_provenance() {
    let edit = overlay(
        "edit",
        json!({}),
        &[
            (
                "patches/data/files.json",
                r#"{"dir/sub/file.png": {"size": 9}, "music:81:fm:0": {"size": 8},
                    "$add": {"New Thing": {"size": 5}, "sfx:B5:0": {"size": 6}},
                    "$delete": ["a~b"]}"#,
            ),
            (
                "patches/data/glyphs.json",
                r#"{":": {"width": 7}, "$add": {"~": {"width": 4}}, "$delete": [" "]}"#,
            ),
            ("patches/data/font.json", r#"{"cursor": "~"}"#),
        ],
    );
    let (result, _) = mount(vec![edit]);
    let content = result.expect("loads");
    assert_eq!(
        file(&content, "files"),
        json!([
            {"path": "dir/sub/file.png", "size": 9},
            {"path": "music:81:fm:0", "size": 8},
            {"path": "Big Sword", "size": 4},
            {"path": "New Thing", "size": 5},
            {"path": "sfx:B5:0", "size": 6}
        ])
    );
    assert_eq!(
        file(&content, "glyphs"),
        json!({":": {"width": 7}, "sfx:B5:0": {"width": 3}, "~": {"width": 4}})
    );
    let ledger = content.ledger().expect("provenance on");
    for (doc, key, f) in [
        ("files", "dir/sub/file.png", "size"),
        ("files", "music:81:fm:0", "size"),
        ("glyphs", ":", "width"),
    ] {
        let path = [
            Seg::Doc(doc.into()),
            Seg::Key(Key::str(key)),
            Seg::Field(f.into()),
        ];
        let writer = ledger.last_writer(&path).and_then(|w| content.writer(w));
        assert_eq!(writer.map(|p| p.as_str()), Some("edit"), "{doc} {key}");
    }
    let deleted = content
        .history()
        .deleted_by(&[Seg::Doc("files".into())], &Key::str("a~b"));
    assert_eq!(
        deleted.and_then(|w| content.writer(w)).map(|p| p.as_str()),
        Some("edit")
    );
}

#[test]
fn text_key_errors_are_located_with_escaped_pointers() {
    for (body, pointer, at) in [
        (
            "{\n  \"dir/sub/file.png\": {\"size\": \"big\"}\n}",
            "/dir~1sub~1file.png/size",
            "data/files.json:2:32",
        ),
        (
            "{\n  \"a~b\": {\"size\": -1}\n}",
            "/a~0b/size",
            "data/files.json:2:19",
        ),
        (
            "{\"$add\": {\"x/y\": {\"size\": 1000}}}",
            "/$add/x~1y/size",
            "data/files.json:1:27",
        ),
    ] {
        let bad = overlay("bad", json!({}), &[("patches/data/files.json", body)]);
        let (result, sources) = mount(vec![bad]);
        let report = result.expect_err(body);
        let [error] = report.errors.as_slice() else {
            panic!("one error: {report}")
        };
        assert_eq!(error.pointer(), pointer, "{body}");
        let rendered = report.render(&sources);
        assert!(
            rendered.contains(&format!("bad/patches/{at}")),
            "{rendered}"
        );
    }
    let unknown = overlay(
        "unknown",
        json!({}),
        &[("patches/data/glyphs.json", r#"{"?": {"width": 1}}"#)],
    );
    let (result, _) = mount(vec![unknown]);
    let report = result.expect_err("no such glyph");
    assert!(matches!(
        &*report.errors[0].kind,
        KitPackErrorKind::Patch(PatchErrorKind::UnknownKey)
    ));
    assert_eq!(report.errors[0].pointer(), "/?");
}

#[test]
fn a_conflict_on_a_text_key_blames_the_later_pack() {
    let first = overlay(
        "first",
        json!({}),
        &[(
            "patches/data/files.json",
            r#"{"music:81:fm:0": {"size": 1}}"#,
        )],
    );
    let second = overlay(
        "second",
        json!({}),
        &[(
            "patches/data/files.json",
            "\n{\"music:81:fm:0\": {\"size\": 2}}",
        )],
    );
    let (result, sources) = mount(vec![first, second]);
    let report = result.expect_err("unordered");
    assert!(matches!(
        &*report.errors[0].kind,
        KitPackErrorKind::Conflict { .. }
    ));
    assert_eq!(report.errors[0].pointer(), "/music:81:fm:0/size");
    let rendered = report.render(&sources);
    assert!(
        rendered.contains("--> second/patches/data/files.json:2:"),
        "{rendered}"
    );
}

#[test]
fn a_reference_to_a_text_key_is_checked_after_merge() {
    let cut = overlay(
        "cut",
        json!({}),
        &[("patches/data/glyphs.json", r#"{"$delete": [":"]}"#)],
    );
    let mut sources = SourceMap::new();
    let root = open(assets_root(), &mut sources);
    let cut = open(cut, &mut sources);
    let report = check(
        &assets_spec(),
        &[&root, &cut],
        &LoadOptions::default(),
        &mut sources,
    );
    let [error] = report.errors.as_slice() else {
        panic!("one error: {report}")
    };
    let KitPackErrorKind::Constraint(Violation::DanglingRef { key, .. }) = &*error.kind else {
        panic!("dangling: {error:?}")
    };
    assert_eq!(key, &Key::str(":"));
}

#[test]
fn a_family_reference_still_needs_an_identifier_key() {
    let mut pack = assets_spec().pack().clone();
    let font = pack.docs.get_mut("font").expect("font");
    font.root = Ty::Struct(StructTy::of(vec![(
        "next",
        FieldDef::req(Ty::Ref {
            table: "levels".into(),
            key: KeyTy::text(64),
        }),
    )]));
    pack.docs.insert(
        "levels".into(),
        DocSpec {
            root: Ty::Struct(StructTy::default()),
            floats: FloatPolicy::Disallow,
            layout: Layout::File,
            extras: Extras::Refuse,
        },
    );
    let error = ContentSpec::builder(pack)
        .file("files", "data/files.json")
        .file("glyphs", "data/glyphs.json")
        .file("font", "data/font.json")
        .each_file("levels", "levels", "json")
        .build()
        .unwrap_err();
    let ContentSpecError::Spec(e) = error else {
        panic!("a spec error: {error:?}")
    };
    assert_eq!(e.problem, SpecProblem::BadTableName);
}

#[test]
fn text_keyed_documents_diff_and_apply_back() {
    let spec = assets_spec();
    for (name, base, edited) in [
        (
            "files",
            json!([{"path": "a/b", "size": 1}, {"path": "x:y", "size": 2}, {"path": "~", "size": 3}]),
            json!([{"path": "x:y", "size": 5}, {"path": "Q R", "size": 1}, {"path": "~", "size": 3}]),
        ),
        (
            "glyphs",
            json!({":": {"width": 1}, "a/b": {"width": 2}}),
            json!({":": {"width": 3}, "~0": {"width": 4}}),
        ),
    ] {
        let doc = &spec.pack().docs[name];
        let base = decode_doc(doc, &DocWire::File(base)).expect("base");
        let target = decode_doc(doc, &DocWire::File(edited)).expect("edited");
        let caps = BTreeSet::new();
        let patch = diff_doc(doc, &base, &target, &caps)
            .expect("diffs")
            .expect("a change");
        let wire = doc_patch_to_wire(doc, &patch);
        let reparsed = parse_doc_patch(doc, &wire, &caps).expect("reparses");
        let mut node = base.clone();
        let mut history = History::default();
        let mut conflicts = Vec::new();
        let mut cx = ApplyCx {
            mod_ix: 0,
            caps: &caps,
            home: None,
            history: &mut history,
            rec: &mut Off,
            conflicts: &mut conflicts,
            path: vec![SegRef::Doc(name)],
        };
        apply_doc(doc, &mut node, &reparsed, &mut cx).expect("applies");
        assert_eq!(
            encode_doc(doc, &node),
            encode_doc(doc, &target),
            "{name}: {wire:?}"
        );
    }
}
