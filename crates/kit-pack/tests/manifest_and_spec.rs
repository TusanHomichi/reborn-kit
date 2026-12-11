//! `mod.json` decoding with typed, located failures, its wire shape and
//! schema, and content specs that refuse inconsistencies before any pack
//! loads.

mod support;

use kit_diag::{FileId, SourceMap};
use kit_pack::content::{ContentSpec, ContentSpecError, Site};
use kit_pack::manifest::{
    GameExt, PackId, PackIdError, PackKind, PackManifest, RelationKind, RelationProblem,
};
use kit_pack::report::{KitPackError, KitPackErrorKind, Report};
use kit_pack::schema::{manifest_schema, pack_id_schema};
use serde_json::{Value, json};
use support::*;

fn decode(v: &Value) -> Result<PackManifest<TestExt>, KitPackError> {
    let text = serde_json::to_string_pretty(v).expect("json");
    let mut sources = SourceMap::new();
    let (file, node) = sources
        .parse("mem", "mod.json", text.into_bytes())
        .expect("parses");
    assert_ne!(file, FileId::SYNTHETIC);
    PackManifest::<TestExt>::from_node(file, &node)
}

fn base() -> Value {
    json!({"schema_version": 1, "id": "tweaks", "name": "Tweaks", "version": "1.2.0", "kind": "overlay"})
}

fn with(key: &str, value: Value) -> Value {
    let mut m = base();
    m[key] = value;
    m
}

#[test]
fn ids_and_versions_fail_with_typed_kinds_at_their_pointer() {
    let err = decode(&with("id", json!("Tweaks"))).unwrap_err();
    assert!(matches!(
        &*err.kind,
        KitPackErrorKind::InvalidPackId { raw, problem: PackIdError::Character } if raw == "Tweaks"
    ));
    assert_eq!(err.pointer(), "/id");
    let err = decode(&with("id", json!("con"))).unwrap_err();
    assert!(matches!(
        &*err.kind,
        KitPackErrorKind::InvalidPackId {
            problem: PackIdError::Reserved,
            ..
        }
    ));
    let err = decode(&with("version", json!("1.2"))).unwrap_err();
    assert!(matches!(&*err.kind, KitPackErrorKind::InvalidVersion { raw, .. } if raw == "1.2"));
    assert_eq!(err.pointer(), "/version");
    let err = decode(&with("requires", json!({"lib": "^nope"}))).unwrap_err();
    assert!(matches!(
        &*err.kind,
        KitPackErrorKind::InvalidVersion { .. }
    ));
    assert_eq!(err.pointer(), "/requires/lib");
    let err = decode(&with("requires", json!({"Lib": "^1"}))).unwrap_err();
    assert!(matches!(&*err.kind, KitPackErrorKind::InvalidPackId { .. }));
    assert_eq!(err.pointer(), "/requires/Lib");
    let err = decode(&with("load_after", json!(["ok", "NOT OK"]))).unwrap_err();
    assert!(matches!(&*err.kind, KitPackErrorKind::InvalidPackId { .. }));
}

#[test]
fn relations_that_contradict_themselves_are_refused_where_they_are_written() {
    let both = |a: (&str, Value), b: (&str, Value)| {
        let mut m = with(a.0, a.1);
        m[b.0] = b.1;
        m
    };
    let cases = [
        (
            with("load_after", json!(["tweaks"])),
            RelationKind::LoadAfter,
            RelationProblem::SelfReference,
            "/load_after",
        ),
        (
            both(("kind", json!("base")), ("load_before", json!(["lib"]))),
            RelationKind::LoadBefore,
            RelationProblem::RootCannotOrder,
            "/load_before",
        ),
        (
            both(("kind", json!("base")), ("requires", json!({"lib": "^1"}))),
            RelationKind::Requires,
            RelationProblem::RootCannotRequire,
            "/requires",
        ),
        (
            both(
                ("kind", json!("total_conversion")),
                ("requires", json!({"lib": "^1"})),
            ),
            RelationKind::Requires,
            RelationProblem::RootCannotRequire,
            "/requires",
        ),
        (
            both(
                ("load_after", json!(["lib"])),
                ("load_before", json!(["lib"])),
            ),
            RelationKind::LoadBefore,
            RelationProblem::Contradictory,
            "/load_before",
        ),
        (
            both(
                ("requires", json!({"lib": "^1"})),
                ("conflicts", json!({"lib": "*"})),
            ),
            RelationKind::Conflicts,
            RelationProblem::RequiresAndConflicts,
            "/conflicts",
        ),
    ];
    for (manifest, kind, why, pointer) in cases {
        let err = decode(&manifest).unwrap_err();
        assert!(
            matches!(
                &*err.kind,
                KitPackErrorKind::Relation { relation, problem, .. }
                    if *relation == kind && *problem == why
            ),
            "{manifest}: {err:?}"
        );
        assert_eq!(err.pointer(), pointer, "{manifest}");
    }
    let ok = both(
        ("load_after", json!(["lib"])),
        ("requires", json!({"lib": "^1"})),
    );
    assert!(decode(&ok).is_ok());
    let root_conflict = both(("kind", json!("base")), ("conflicts", json!({"lib": "*"})));
    assert!(decode(&root_conflict).is_ok(), "a root may still conflict");
}

#[test]
fn errors_read_as_one_line_naming_the_pack_and_the_pointer() {
    let err = decode(&with("load_after", json!(["tweaks"]))).unwrap_err();
    assert_eq!(
        err.to_string(),
        "LoadAfter `tweaks`: SelfReference at `/load_after`"
    );
    let pack = kit_pack::manifest::PackId::new("tweaks").expect("id");
    let report = Report {
        errors: vec![err.in_pack(&pack)],
    };
    assert_eq!(
        report.to_string(),
        "[tweaks] LoadAfter `tweaks`: SelfReference at `/load_after`\n"
    );
    let at_root = decode(&json!([])).unwrap_err();
    assert_eq!(at_root.to_string(), "mod.json must be an object");
    assert_eq!(
        PackIdError::Reserved.to_string(),
        "pack id is a reserved Windows device name"
    );
}

#[test]
fn a_game_extension_leaves_saves_alone_unless_it_says_otherwise() {
    #[derive(Debug, Default, serde::Deserialize)]
    struct Plain {}
    impl GameExt for Plain {
        const NAMESPACE: &'static str = "plain";
    }
    for kind in [
        PackKind::Base,
        PackKind::Sandbox,
        PackKind::TotalConversion,
        PackKind::Overlay,
    ] {
        assert!(!Plain::default().affects_saves(kind));
    }
}

#[test]
fn capabilities_and_the_game_block_decode_strictly() {
    let mut m = with("capabilities", json!(["engine-patch"]));
    m["game"] = json!({"testgame": {"new_start": true}});
    let manifest = decode(&m).expect("valid");
    assert!(manifest.capabilities.contains("engine-patch"));
    assert!(manifest.game.new_start);
    m["game"] = json!({"testgame": {"new_strat": true}});
    let err = decode(&m).unwrap_err();
    assert_eq!(err.pointer(), "/game/testgame/new_strat");
    m["game"] = json!({"othergame": {}});
    assert!(matches!(
        &*decode(&m).unwrap_err().kind,
        KitPackErrorKind::WrongGame { found, .. } if found == "othergame"
    ));
}

#[test]
fn content_specs_refuse_inconsistencies() {
    let build =
        |f: fn(kit_pack::content::ContentSpecBuilder) -> kit_pack::content::ContentSpecBuilder| {
            f(ContentSpec::builder(pack_spec()))
                .build()
                .map(|_| ())
                .unwrap_err()
        };
    let full = |b: kit_pack::content::ContentSpecBuilder| {
        b.file("items", "data/items.json")
            .merged_dir("dialogue", "data/dialogue", "json")
            .each_file("maps", "maps", "json")
    };
    assert_eq!(
        build(|b| b.file("items", "data/items.json")),
        ContentSpecError::Unplaced("dialogue".into())
    );
    assert_eq!(
        build(|b| b
            .file("items", "data/items.json")
            .file("dialogue", "data/dialogue.json")
            .each_file("maps", "maps", "json")),
        ContentSpecError::LayoutMismatch("dialogue".into())
    );
    assert_eq!(
        build(|b| b
            .file("items", "data/dialogue/items.json")
            .merged_dir("dialogue", "data/dialogue", "json")
            .each_file("maps", "maps", "json")),
        ContentSpecError::Overlap("dialogue".into(), "items".into())
    );
    assert_eq!(
        build(|b| b
            .file("items", "patches/items.json")
            .merged_dir("dialogue", "data/dialogue", "json")
            .each_file("maps", "maps", "json")),
        ContentSpecError::ReservedDir("items".into())
    );
    assert_eq!(
        build(|b| b
            .file("items", "data/items.json")
            .merged_dir("dialogue", "data/dialogue", "json")
            .each_file("maps", "maps", "json")
            .lazy("items")),
        ContentSpecError::LazyNamedTable("items".into())
    );
    assert_eq!(
        build(|b| b
            .file("items", "../items.json")
            .merged_dir("dialogue", "data/dialogue", "json")
            .each_file("maps", "maps", "json")),
        ContentSpecError::BadPath("../items.json".into())
    );
    let err = full(ContentSpec::builder(pack_spec()))
        .extra_dir("maps/scripts")
        .build()
        .unwrap_err();
    assert!(matches!(err, ContentSpecError::Overlap(..)), "{err:?}");
    let err = full(ContentSpec::builder(pack_spec()))
        .codec(Site::Rows("items".into()), Lines)
        .build()
        .unwrap_err();
    assert_eq!(err, ContentSpecError::CodecWritesUnknown("text"));
    let err = full(ContentSpec::builder(pack_spec()))
        .codec(Site::Root("dialogue".into()), Lines)
        .build()
        .unwrap_err();
    assert_eq!(err, ContentSpecError::BadSite("dialogue".into()));
    let err = full(ContentSpec::builder(pack_spec()))
        .presentation_only("map")
        .build()
        .unwrap_err();
    assert_eq!(err, ContentSpecError::UnknownDoc("map".into()));
    assert!(full(ContentSpec::builder(pack_spec())).build().is_ok());
}

fn validator(schema: &Value) -> jsonschema::Validator {
    jsonschema::draft202012::new(schema).expect("schema compiles")
}

/// Serializing gives the wire shape: it validates against the generated
/// schema and decodes back to the same manifest.
#[test]
fn a_manifest_serializes_to_what_its_schema_accepts_and_decodes_back() {
    let schema = validator(&manifest_schema::<TestExt>());
    let full = json!({
        "schema_version": 1,
        "id": "rebalance",
        "name": "Rebalance",
        "version": "2.1.0-beta.1+build.7",
        "kind": "overlay",
        "authors": ["someone"],
        "description": "Prices and drops.",
        "capabilities": ["code-fields"],
        "requires": {"lib": "^1.2"},
        "load_after": ["ui", "art"],
        "load_before": ["late"],
        "conflicts": {"other": ">=2, <3"},
        "game": {"testgame": {"new_start": true}},
    });
    for text in [base(), full, with("kind", json!("total_conversion"))] {
        let manifest = decode(&text).expect("decodes");
        let wire = serde_json::to_value(&manifest).expect("serializes");
        assert!(schema.is_valid(&wire), "{wire}");
        assert_eq!(decode(&wire).expect("decodes back"), manifest, "{wire}");
    }
}

/// The schema refuses what the decoder refuses, where JSON Schema can say
/// it; version ranges are text only the decoder checks.
#[test]
fn the_manifest_schema_refuses_what_the_decoder_refuses() {
    let schema = validator(&manifest_schema::<TestExt>());
    for bad in [
        with("id", json!("Tweaks")),
        with("id", json!("con.mod")),
        with("kind", json!("addon")),
        with("version", json!("1.2")),
        with("schema_version", json!(2)),
        with("extra", json!(1)),
        with("load_after", json!(["-x"])),
        with("requires", json!({"Lib": "^1"})),
        with("game", json!({"othergame": {}})),
        with("game", json!({"testgame": {"new_strat": true}})),
    ] {
        assert!(decode(&bad).is_err(), "decoder accepts {bad}");
        assert!(!schema.is_valid(&bad), "schema accepts {bad}");
    }
    assert!(decode(&with("requires", json!({"lib": "^^1"}))).is_err());
}

#[test]
fn the_id_and_version_patterns_agree_with_the_parsers() {
    let ids = validator(&pack_id_schema());
    let long = "a".repeat(64);
    let longer = "a".repeat(65);
    for raw in [
        "a",
        "0",
        "my-mod",
        "my_mod.v2",
        "con",
        "con.x",
        "conx",
        "lpt9",
        "lpt10",
        "",
        "-a",
        ".a",
        "_a",
        "A",
        "a+b",
        "a~b",
        "é",
        "a b",
        &long,
        &longer,
    ] {
        assert_eq!(
            ids.is_valid(&json!(raw)),
            PackId::new(raw).is_ok(),
            "{raw:?}"
        );
    }
    let schema = manifest_schema::<TestExt>();
    let versions = validator(&schema["properties"]["version"]);
    for raw in [
        "1.0.0",
        "0.0.0",
        "10.20.30",
        "1.0.0-alpha",
        "1.0.0-alpha.1",
        "1.0.0-0.3.7",
        "1.0.0-x-y-z.--",
        "1.0.0+build.1",
        "1.0.0-rc.1+build.1",
        "1",
        "1.0",
        "01.0.0",
        "1.0.0-01",
        "1.0.0-",
        "1.0.0+",
        "v1.0.0",
        " 1.0.0",
        "1.0.0-a..b",
    ] {
        assert_eq!(
            versions.is_valid(&json!(raw)),
            semver::Version::parse(raw).is_ok(),
            "{raw:?}"
        );
    }
}
