//! The codec-aware patch schema ([`ContentSpec::patch_schema`]): without
//! codecs it is exactly the engine's patch schema, and with them the
//! independent `jsonschema` validator agrees with the loader on patches
//! that use, misuse and misplace shorthands.

mod quests;
mod support;

use kit_diag::SourceMap;
use kit_pack::content::ContentSpec;
use kit_pack::loader::{LoadOptions, check};
use kit_pack::schema::patch_schema;
use kit_pack::source::MemorySource;
use serde_json::{Value, json};
use std::collections::BTreeSet;
use support::{open, overlay};

fn validator(spec: &ContentSpec, doc: &str) -> jsonschema::Validator {
    let schema = spec
        .patch_schema(doc, &BTreeSet::new())
        .unwrap_or_else(|| panic!("schema of {doc}"));
    jsonschema::draft202012::new(&schema).expect("compiles")
}

#[test]
fn without_codecs_the_content_schema_is_the_engine_schema() {
    let caps = BTreeSet::from(["engine-patch".to_owned()]);
    for (spec, unbound) in [
        (quests::plain_builder().build().expect("spec"), None),
        (support::content_spec(), Some("items")),
    ] {
        for (name, doc) in &spec.pack().docs {
            if unbound.is_some_and(|u| u != name) {
                continue;
            }
            for c in [BTreeSet::new(), caps.clone()] {
                assert_eq!(
                    spec.patch_schema(name, &c),
                    Some(patch_schema(doc, &c)),
                    "{name}"
                );
            }
        }
    }
    assert_eq!(support::content_spec().patch_schema("nowhere", &caps), None);
}

#[test]
fn the_engine_schema_still_refuses_shorthand_keys() {
    let spec = quests::content_spec();
    let engine =
        jsonschema::draft202012::new(&patch_schema(&spec.pack().docs["quests"], &BTreeSet::new()))
            .expect("compiles");
    let patch = json!({"trees": {"1": {"entries": {"greet": {"say": "Hi"}}}}});
    assert!(!engine.is_valid(&patch));
    assert!(validator(&spec, "quests").is_valid(&patch));
}

/// Whether the loader accepts `body` as `path` in one overlay, every lazy
/// document composed.
fn runtime_ok(spec: &ContentSpec, root: MemorySource, path: &str, body: &Value) -> bool {
    let mut sources = SourceMap::new();
    let root = open(root, &mut sources);
    let text = body.to_string();
    let patch = open(overlay("mod", json!({}), &[(path, &text)]), &mut sources);
    check(
        spec,
        &[&root, &patch],
        &LoadOptions::default(),
        &mut sources,
    )
    .errors
    .is_empty()
}

/// Each case: document, patch file, body, and whether both accept it.
fn cases() -> Vec<(&'static str, &'static str, Value, bool)> {
    let quest = |body: Value, ok: bool| ("quests", "patches/data/quests.json", body, ok);
    let entry =
        |row: Value, ok: bool| quest(json!({"trees": {"1": {"entries": {"greet": row}}}}), ok);
    let added = |row: Value, ok: bool| {
        quest(
            json!({"trees": {"1": {"entries": {"$add": {"bye": row}}}}}),
            ok,
        )
    };
    let room = |body: Value, ok: bool| ("rooms", "patches/rooms/hall.json", body, ok);
    vec![
        quest(json!({"title": "New"}), true),
        entry(json!({"speaker": "x"}), true),
        entry(json!({"say": "Hi|there"}), true),
        entry(json!({"say": "Hi", "mood": "glad"}), true),
        entry(json!({"shout": "hey"}), true),
        entry(json!({"say": "Hi", "speaker": "x"}), true),
        // Shorthand beside a field its codec writes.
        entry(json!({"say": "Hi", "text": ["x"]}), false),
        entry(json!({"mood": "glad", "face": 1}), false),
        // Two codecs writing one field (a patch constraint).
        entry(json!({"say": "Hi", "shout": "x"}), false),
        // Values the codec refuses, which its key schema says.
        entry(json!({"say": ""}), false),
        entry(json!({"say": 3}), false),
        entry(json!({"mood": "sly"}), false),
        // A key in the wrong place.
        quest(json!({"trees": {"1": {"say": "x"}}}), false),
        quest(json!({"say": "x"}), false),
        quest(
            json!({"trees": {"1": {"steps": {"1": {"mood": "glad"}}}}}),
            false,
        ),
        // Complete values.
        entry(json!({"$replace": {"speaker": "a", "say": "b"}}), false),
        quest(
            json!({"trees": {"1": {"entries": {"$replace": {"e": {"speaker": "a", "say": "b"}}}}}}),
            false,
        ),
        quest(
            json!({"trees": {"$add": {"5": {"label": "x", "steps": [],
                "entries": {"e": {"speaker": "a", "say": "b"}}}}}}),
            false,
        ),
        // Added rows.
        added(json!({"speaker": "cook", "text": ["Hi"]}), true),
        added(json!({"speaker": "cook", "say": "See|you"}), true),
        added(json!({"speaker": "cook", "say": "See", "face": 2}), true),
        added(json!({"speaker": "cook", "say": "a", "text": ["b"]}), false),
        added(json!({"speaker": "cook", "shout": "hey"}), false),
        added(json!({"say": "See"}), false),
        added(json!({"speaker": "cook"}), false),
        quest(
            json!({"trees": {"1": {"steps": {"1": {"say": "Run"}}}}}),
            true,
        ),
        room(json!({"notes": {"sign": {"say": "Open"}}}), true),
        room(
            json!({"notes": {"$add": {"exit": {"speaker": "a", "say": "Out"}}}}),
            true,
        ),
        room(json!({"name": "x", "say": "y"}), false),
        room(json!({"notes": {"sign": {"say": "x", "text": []}}}), false),
        (
            "scenes",
            "patches/data/scenes/one.json",
            json!({"dawn": {"cues": {"a": {"say": "Chirp"}}}}),
            true,
        ),
        (
            "scenes",
            "patches/data/scenes/one.json",
            json!({"dawn": {"say": "Chirp"}}),
            false,
        ),
    ]
}

#[test]
fn the_codec_schema_agrees_with_the_loader() {
    let spec = quests::content_spec();
    for (doc, path, body, ok) in cases() {
        let runtime = runtime_ok(&spec, quests::root_source(), path, &body);
        let schema = validator(&spec, doc).is_valid(&body);
        assert_eq!(runtime, ok, "loader on {doc}: {body}");
        assert_eq!(schema, ok, "schema of {doc}: {body}");
    }
}

#[test]
fn an_added_row_shorthand_needs_the_codecs_row_schema() {
    // `Say` at the steps site expands added rows but offers no schema for
    // them, so the schema is stricter than the loader there.
    let spec = quests::content_spec();
    let body = json!({"trees": {"1": {"steps": {"$add": {"2": {"cue": "end", "say": "Done"}}}}}});
    assert!(runtime_ok(
        &spec,
        quests::root_source(),
        "patches/data/quests.json",
        &body
    ));
    assert!(!validator(&spec, "quests").is_valid(&body));
}

#[test]
fn root_and_table_sites_of_the_loader_tests_get_their_keys() {
    let spec = support::content_spec();
    let maps = validator(&spec, "maps");
    assert!(maps.is_valid(&json!({"shift": 3})));
    assert!(maps.is_valid(&json!({"shift": 3, "name": "x"})));
    assert!(!maps.is_valid(&json!({"shift": 3, "palette": 1})));
    assert!(
        !maps.is_valid(&json!({"$replace": {"name": "x", "palette": 1, "tiles": [], "shift": 1}}))
    );
    let dialogue = validator(&spec, "dialogue");
    assert!(dialogue.is_valid(&json!({"hello": {"say": "a|b"}})));
    assert!(!dialogue.is_valid(&json!({"hello": {"say": "a", "text": []}})));
    assert!(!dialogue.is_valid(&json!({"$add": {"new": {"speaker": "x", "say": "a"}}})));
}

#[test]
fn nullable_nested_site_patch_schema_agrees_with_loader() {
    use kit_pack::key::KeyTy;
    use kit_pack::num::FloatPolicy;
    use kit_pack::ty::{
        DocSpec, Encoding, Extras, FieldDef, Layout, PackSpec, Rows, StructTy, TableSpec, Ty,
    };
    use quests::{SayEntry, str_ty};
    use std::collections::BTreeMap;

    let entry = Ty::Struct(StructTy::of(vec![
        ("speaker", FieldDef::req(str_ty(16))),
        (
            "text",
            FieldDef::req(Ty::List {
                item: Box::new(str_ty(40)),
                max_items: 4,
            }),
        ),
        ("face", FieldDef::opt(Ty::Int { min: 0, max: 9 })),
    ]));
    let table = Ty::Table(Box::new(TableSpec {
        name: None,
        key: KeyTy::str(16),
        encoding: Encoding::MapObject,
        rows: Rows::Uniform(entry),
        add: true,
        delete: true,
        min_rows: 0,
        max_rows: None,
    }));
    let sys_struct = Ty::Struct(StructTy::of(vec![("messages", FieldDef::req(table))]));
    let doc = DocSpec {
        root: Ty::Struct(StructTy::of(vec![
            ("title", FieldDef::req(str_ty(16))),
            (
                "system_messages",
                FieldDef::opt(Ty::Nullable(Box::new(sys_struct))),
            ),
        ])),
        floats: FloatPolicy::Disallow,
        layout: Layout::File,
        extras: Extras::Refuse,
    };
    let spec = ContentSpec::builder(PackSpec {
        docs: BTreeMap::from([("dialogue".into(), doc)]),
        budgets: Vec::new(),
    })
    .file("dialogue", "data/dialogue.json")
    .codec(
        quests::nested("dialogue", "system_messages/messages"),
        SayEntry,
    )
    .build()
    .expect("spec");

    let root = MemorySource::new("root")
        .with("mod.json", support::manifest("base", "base", json!({})))
        .with(
            "data/dialogue.json",
            r#"{"title": "Main", "system_messages": {"messages": {"ok": {"speaker": "sys", "text": ["Hi"]}}}}"#,
        );
    let raw_schema = spec
        .patch_schema("dialogue", &BTreeSet::new())
        .expect("dialogue schema");
    jsonschema::meta::validate(&raw_schema).expect("draft 2020-12 meta-schema");
    let schema = validator(&spec, "dialogue");
    for (body, ok) in [
        (json!({"system_messages": null}), true),
        (json!({"system_messages": {"$unset": true}}), true),
        (
            json!({"system_messages": {"messages": {"ok": {"say": "A|B"}}}}),
            true,
        ),
        (
            json!({"system_messages": {"messages": {"$add": {"new": {"speaker": "sys", "say": "New"}}}}}),
            true,
        ),
        (
            json!({"system_messages": {"messages": {"ok": {"say": "A", "text": ["A"]}}}}),
            false,
        ),
        (
            json!({"system_messages": {"$replace": {"messages": {"ok": {"speaker": "sys", "say": "Hi"}}}}}),
            false,
        ),
    ] {
        assert_eq!(
            runtime_ok(&spec, root.clone(), "patches/data/dialogue.json", &body),
            ok,
            "loader on {body}"
        );
        assert_eq!(schema.is_valid(&body), ok, "schema on {body}");
    }
}
