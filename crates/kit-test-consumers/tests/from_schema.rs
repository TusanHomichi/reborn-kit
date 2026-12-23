//! Consumer proof that `ty_from_schema` and `union_ty` serve both strict-int
//! multi-reader packs and float-bearing (F32 & mixed-width F64) opaque-grid
//! packs through public APIs.

use kit_diag::SourceMap;
use kit_pack::content::ContentSpec;
use kit_pack::manifest::{GameExt, PackKind};
use kit_pack::num::{FloatPolicy, FloatWidth};
use kit_pack::source::MemorySource;
use kit_pack::ty::{
    DocSpec, Extras, Layout, PackSpec, SchemaDeriveOptions, Ty, ty_from_schema, union_ty,
};
use kit_pack::{LoadOptions, load, open_pack};
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::collections::BTreeMap;
use std::sync::Arc;

#[derive(Debug, Default, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct NoExt {}

impl GameExt for NoExt {
    const NAMESPACE: &'static str = "demo";
}

#[test]
fn strict_int_multi_reader_and_float_opaque_game_specs_load() {
    let reader_a = json!({
        "type": "object",
        "required": ["hp"],
        "properties": {
            "hp": { "type": "integer", "format": "uint16" }
        }
    });
    let reader_b = json!({
        "type": "object",
        "required": ["name"],
        "properties": {
            "name": { "type": "string" }
        }
    });
    let strict_opts = SchemaDeriveOptions::new().disallow_floats();
    let ty_a = ty_from_schema(&reader_a, &strict_opts)
        .into_strict_int()
        .expect("reader_a has no floats");
    let ty_b = ty_from_schema(&reader_b, &strict_opts)
        .into_strict_int()
        .expect("reader_b has no floats");
    let hero_ty = union_ty(ty_a, ty_b).expect("readers agree");

    let map_schema = json!({
        "type": "object",
        "required": ["gravity", "tiles"],
        "properties": {
            "gravity": { "type": "number", "format": "float" },
            "tiles": {
                "type": "array",
                "items": { "type": "integer", "format": "uint16" },
                "x-demo-opaque": true
            }
        }
    });
    let map_derived = ty_from_schema(
        &map_schema,
        &SchemaDeriveOptions::new()
            .allow_floats()
            .with_opaque_marker("x-demo-opaque"),
    );
    assert_eq!(
        map_derived.floats,
        FloatPolicy::Allow {
            width: FloatWidth::F32
        }
    );
    let Ty::Struct(ref map_st) = map_derived.ty else {
        panic!("expected struct for map");
    };
    assert_eq!(map_st.fields["tiles"].ty, Ty::Any);

    let physics_schema = json!({
        "type": "object",
        "required": ["coarse", "exact"],
        "properties": {
            "coarse": { "type": "number", "format": "float" },
            "exact": { "type": "number", "format": "double" }
        }
    });
    let physics_derived =
        ty_from_schema(&physics_schema, &SchemaDeriveOptions::new().allow_floats());
    assert_eq!(
        physics_derived.floats,
        FloatPolicy::Allow {
            width: FloatWidth::F64
        }
    );

    let mut docs = BTreeMap::new();
    docs.insert(
        "hero".to_owned(),
        DocSpec {
            root: hero_ty,
            floats: FloatPolicy::Disallow,
            layout: Layout::File,
            extras: Extras::Refuse,
        },
    );
    docs.insert(
        "map".to_owned(),
        DocSpec {
            root: map_derived.ty,
            floats: map_derived.floats,
            layout: Layout::File,
            extras: Extras::Refuse,
        },
    );
    docs.insert(
        "physics".to_owned(),
        DocSpec {
            root: physics_derived.ty,
            floats: physics_derived.floats,
            layout: Layout::File,
            extras: Extras::Refuse,
        },
    );
    let content_spec = ContentSpec::builder(PackSpec {
        docs,
        budgets: Vec::new(),
    })
    .file("hero", "data/hero.json")
    .file("map", "data/map.json")
    .file("physics", "data/physics.json")
    .build()
    .expect("valid content spec");

    let base_src = MemorySource::new("demo-base")
        .with(
            "mod.json",
            json!({
                "schema_version": 1,
                "id": "demo-base",
                "name": "Demo Base",
                "version": "1.0.0",
                "kind": "base",
                "game": { "demo": {} }
            })
            .to_string(),
        )
        .with("data/hero.json", r#"{"hp": 120, "name": "Rowan"}"#)
        .with(
            "data/map.json",
            r#"{"gravity": 0.123456789, "tiles": [1, 2, 3]}"#,
        )
        .with(
            "data/physics.json",
            r#"{"coarse": 0.123456789, "exact": 0.1234567890123456}"#,
        );

    let mut sources = SourceMap::new();
    let base = open_pack::<NoExt>(Arc::new(base_src), &mut sources).expect("open base pack");
    assert_eq!(base.manifest.kind, PackKind::Base);

    let loaded = load(
        &content_spec,
        &[&base],
        &LoadOptions::default(),
        &mut sources,
    )
    .expect("load base");
    let hero_json: serde_json::Value = loaded.decode_as("hero").expect("hero doc");
    assert_eq!(hero_json["hp"], 120);
    assert_eq!(hero_json["name"], "Rowan");

    let map_json: serde_json::Value = loaded.decode_as("map").expect("map doc");
    assert_eq!(map_json["tiles"], json!([1, 2, 3]));
    // F32 policy narrows 0.123456789 to its shortest f32 decimal (0.12345679).
    let expected_f32: f64 = 0.123_456_79_f64;
    assert_eq!(map_json["gravity"].as_f64(), Some(expected_f32));
    assert_ne!(map_json["gravity"].as_f64(), Some(0.123_456_789));

    let physics_json: serde_json::Value = loaded.decode_as("physics").expect("physics doc");
    // Mixed-width F64 policy keeps full f64 precision for every float in the document.
    assert_eq!(physics_json["coarse"].as_f64(), Some(0.123_456_789));
    assert_eq!(
        physics_json["exact"].as_f64(),
        Some(0.123_456_789_012_345_6)
    );
}
