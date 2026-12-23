//! Integration tests for `kit_pack::ty::{ty_from_schema, union_ty}`.

use kit_pack::num::{FloatPolicy, FloatWidth, SAFE_INT};
use kit_pack::ty::{
    DocSpec, Extras, FieldDef, Layout, PackSpec, SchemaDeriveOptions, StructTy, Ty, ty_from_schema,
    union_ty, validate_spec,
};
use schemars::JsonSchema;
use schemars::generate::SchemaSettings;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::BTreeMap;

fn check_valid_doc(ty: Ty, floats: FloatPolicy) {
    let mut docs = BTreeMap::new();
    docs.insert(
        "doc".to_owned(),
        DocSpec {
            root: ty,
            floats,
            layout: Layout::File,
            extras: Extras::Refuse,
        },
    );
    let spec = PackSpec {
        docs,
        budgets: Vec::new(),
    };
    validate_spec(&spec).expect("derived type must satisfy validate_spec");
}

#[derive(Serialize, Deserialize, JsonSchema)]
enum Role {
    #[serde(rename = "knight")]
    Knight,
    #[serde(rename = "mage")]
    Mage,
}

#[derive(Serialize, Deserialize, JsonSchema)]
#[serde(tag = "kind", rename_all = "snake_case")]
enum Action {
    Strike { power: u16, shared: u8 },
    Guard { shared: u8, bonus: bool },
}

#[derive(Serialize, Deserialize, JsonSchema)]
struct UnitRecord {
    name: String,
    hp: u16,
    offset: i8,
    #[serde(default)]
    note: Option<String>,
    role: Role,
    action: Action,
    tags: Vec<String>,
    extra_map: BTreeMap<String, u32>,
}

#[test]
fn derives_real_schemars_draft_2020_12_and_default() {
    let from_macro = schemars::schema_for!(UnitRecord);
    let from_draft = SchemaSettings::draft2020_12()
        .into_generator()
        .into_root_schema_for::<UnitRecord>();

    for schema in [from_macro.as_value(), from_draft.as_value()] {
        let derived = ty_from_schema(schema, &SchemaDeriveOptions::new().disallow_floats());
        assert_eq!(derived.floats, FloatPolicy::Disallow);
        assert!(derived.float_paths.is_empty());

        let ty = derived.into_strict_int().expect("no floats in UnitRecord");
        check_valid_doc(ty.clone(), FloatPolicy::Disallow);

        let Ty::Struct(st) = ty else {
            panic!("expected struct, got {ty:?}");
        };
        assert!(st.fields["name"].required);
        assert_eq!(
            st.fields["hp"].ty,
            Ty::Int {
                min: 0,
                max: i64::from(u16::MAX)
            }
        );
        assert_eq!(
            st.fields["offset"].ty,
            Ty::Int {
                min: i64::from(i8::MIN),
                max: i64::from(i8::MAX)
            }
        );
        assert!(!st.fields["note"].required);
        assert!(matches!(st.fields["note"].ty, Ty::Nullable(_)));
        assert_eq!(
            st.fields["role"].ty,
            Ty::Enum(vec!["knight".to_owned(), "mage".to_owned()])
        );
        let Ty::Union(u) = &st.fields["action"].ty else {
            panic!(
                "expected union for Action, got {:?}",
                st.fields["action"].ty
            );
        };
        assert_eq!(u.kind_field, "kind");
        assert!(u.variants.contains_key("strike"));
        assert!(u.variants.contains_key("guard"));
        assert!(!u.variants["strike"].fields.contains_key("kind"));
        assert_eq!(
            st.fields["tags"].ty,
            Ty::List {
                item: Box::new(Ty::Str {
                    max_chars: u32::MAX,
                    charset: None
                }),
                max_items: u32::MAX,
            }
        );
        assert_eq!(st.fields["extra_map"].ty, Ty::Any);
    }
}

#[derive(Serialize, Deserialize, JsonSchema)]
struct FloatDocF32 {
    speed: f32,
}

#[derive(Serialize, Deserialize, JsonSchema)]
struct FloatDocMixed {
    speed: f32,
    precise: f64,
}

#[test]
fn float_width_widening_and_disallow_paths() {
    let s32 = schemars::schema_for!(FloatDocF32);
    let d32 = ty_from_schema(s32.as_value(), &SchemaDeriveOptions::new().allow_floats());
    assert_eq!(
        d32.floats,
        FloatPolicy::Allow {
            width: FloatWidth::F32
        }
    );
    assert_eq!(d32.float_paths, vec!["/speed"]);
    check_valid_doc(d32.ty, d32.floats);

    let smix = schemars::schema_for!(FloatDocMixed);
    let dmix = ty_from_schema(smix.as_value(), &SchemaDeriveOptions::new().allow_floats());
    assert_eq!(
        dmix.floats,
        FloatPolicy::Allow {
            width: FloatWidth::F64
        }
    );
    assert_eq!(dmix.float_paths, vec!["/precise", "/speed"]);
    check_valid_doc(dmix.ty, dmix.floats);

    let strict = ty_from_schema(
        smix.as_value(),
        &SchemaDeriveOptions::new().disallow_floats(),
    );
    assert_eq!(strict.floats, FloatPolicy::Disallow);
    let errs = strict.into_strict_int().expect_err("must reject floats");
    assert_eq!(errs, vec!["/precise", "/speed"]);
}

#[test]
fn handles_allof_pattern_properties_single_enum_and_opaque_marker() {
    let schema = json!({
        "$defs": {
            "Wrapped": {
                "type": "integer",
                "format": "uint8"
            }
        },
        "type": "object",
        "required": ["wrapped", "grid", "mode", "pat_map"],
        "properties": {
            "wrapped": {
                "allOf": [{ "$ref": "#/$defs/Wrapped" }]
            },
            "grid": {
                "type": "array",
                "items": { "type": "integer" },
                "x-game-opaque": true
            },
            "mode": {
                "oneOf": [
                    { "enum": ["alpha"] },
                    { "const": "beta" }
                ]
            },
            "pat_map": {
                "type": "object",
                "patternProperties": {
                    "^[a-z]+$": { "type": "integer" }
                }
            }
        }
    });

    let derived = ty_from_schema(
        &schema,
        &SchemaDeriveOptions::new()
            .disallow_floats()
            .with_opaque_marker("x-game-opaque"),
    );
    assert!(derived.float_paths.is_empty());
    check_valid_doc(derived.ty.clone(), derived.floats);

    let Ty::Struct(st) = derived.ty else {
        panic!("expected struct");
    };
    assert_eq!(st.fields["wrapped"].ty, Ty::Int { min: 0, max: 255 });
    assert_eq!(st.fields["grid"].ty, Ty::Any);
    assert_eq!(
        st.fields["mode"].ty,
        Ty::Enum(vec!["alpha".to_owned(), "beta".to_owned()])
    );
    assert_eq!(st.fields["pat_map"].ty, Ty::Any);
}

#[test]
fn recursion_in_standalone_ref_and_ref_with_properties_is_safe() {
    let schema = json!({
        "$defs": {
            "Tree": {
                "type": "object",
                "required": ["val"],
                "properties": {
                    "val": { "type": "integer", "format": "int16" },
                    "child": { "$ref": "#/$defs/Tree" }
                }
            },
            "BaseNode": {
                "type": "object",
                "required": ["tag"],
                "properties": {
                    "tag": { "const": "node" },
                    "next": { "$ref": "#/$defs/BaseNode" }
                }
            }
        },
        "type": "object",
        "properties": {
            "tree": { "$ref": "#/$defs/Tree" },
            "ext": {
                "type": "object",
                "$ref": "#/$defs/BaseNode",
                "required": ["extra"],
                "properties": {
                    "extra": { "type": "boolean" }
                }
            }
        }
    });

    let derived = ty_from_schema(&schema, &SchemaDeriveOptions::new().disallow_floats());
    check_valid_doc(derived.ty.clone(), derived.floats);

    let Ty::Struct(root) = derived.ty else {
        panic!("expected struct");
    };
    let Ty::Struct(tree) = &root.fields["tree"].ty else {
        panic!("expected tree struct");
    };
    assert_eq!(tree.fields["child"].ty, Ty::Any);

    let Ty::Struct(ext) = &root.fields["ext"].ty else {
        panic!("expected ext struct, got {:?}", root.fields["ext"].ty);
    };
    assert!(ext.fields["tag"].required);
    assert_eq!(ext.fields["tag"].ty, Ty::Enum(vec!["node".to_owned()]));
    assert!(ext.fields["extra"].required);
    assert_eq!(ext.fields["extra"].ty, Ty::Bool);
    assert_eq!(ext.fields["next"].ty, Ty::Any);
}

#[test]
fn sanitizes_invalid_schema_constructs_so_validate_spec_always_holds() {
    let schema = json!({
        "type": "object",
        "properties": {
            "nested_null": {
                "anyOf": [
                    { "type": ["string", "null"] },
                    { "type": "null" }
                ]
            },
            "empty_enum": { "enum": [] },
            "inverted_int": { "type": "integer", "minimum": 10, "maximum": 5 },
            "huge_int": { "type": "integer", "minimum": -9_000_000_000_000_000_000_i64, "maximum": 9_000_000_000_000_000_000_i64 },
            "inverted_float": { "type": "number", "format": "float", "minimum": 10.0, "maximum": 2.0 },
            "dollar_obj": {
                "type": "object",
                "properties": { "$reserved": { "type": "boolean" } }
            },
            "bad_union": {
                "oneOf": [
                    {
                        "type": "object",
                        "required": ["kind"],
                        "properties": {
                            "kind": { "const": "a" },
                            "v": { "type": "integer", "format": "uint8" }
                        }
                    },
                    {
                        "type": "object",
                        "required": ["kind"],
                        "properties": {
                            "kind": { "const": "b" },
                            "v": { "type": "string" }
                        }
                    }
                ]
            }
        }
    });

    let derived = ty_from_schema(&schema, &SchemaDeriveOptions::new().allow_floats());
    check_valid_doc(derived.ty.clone(), derived.floats);

    let Ty::Struct(st) = derived.ty else {
        panic!("expected struct");
    };
    assert_eq!(
        st.fields["nested_null"].ty,
        Ty::Nullable(Box::new(Ty::Str {
            max_chars: u32::MAX,
            charset: None
        }))
    );
    assert_eq!(st.fields["empty_enum"].ty, Ty::Any);
    assert_eq!(st.fields["inverted_int"].ty, Ty::Any);
    assert_eq!(
        st.fields["huge_int"].ty,
        Ty::Int {
            min: -SAFE_INT,
            max: SAFE_INT
        }
    );
    assert_eq!(st.fields["inverted_float"].ty, Ty::Any);
    assert_eq!(st.fields["dollar_obj"].ty, Ty::Any);
    assert_eq!(st.fields["bad_union"].ty, Ty::Any);
}

#[test]
fn detects_floats_inside_allof_numeric_enum_multitype_and_opaque_fallbacks() {
    let schema = json!({
        "type": "object",
        "properties": {
            "clamped_num": {
                "allOf": [
                    { "type": "number", "format": "float" },
                    { "minimum": 0.0 }
                ]
            },
            "num_enum": {
                "type": "number",
                "enum": [0.5, 1.5]
            },
            "bare_float_enum": {
                "enum": [0.25, 0.75]
            },
            "multi_type": {
                "type": ["object", "array"],
                "properties": {
                    "scale": { "type": "number", "format": "float" }
                }
            },
            "weights": {
                "type": "object",
                "additionalProperties": { "type": "number", "format": "float" }
            },
            "mixed_obj": {
                "type": "object",
                "properties": { "id": { "type": "integer" } },
                "additionalProperties": { "type": "number", "format": "float" }
            },
            "pair": {
                "type": "array",
                "prefixItems": [
                    { "type": "integer" },
                    { "type": "number" }
                ]
            },
            "failed_union": {
                "oneOf": [
                    {
                        "type": "object",
                        "required": ["kind"],
                        "properties": {
                            "kind": { "const": "a" },
                            "shared": { "type": "integer" }
                        }
                    },
                    {
                        "type": "object",
                        "required": ["kind"],
                        "properties": {
                            "kind": { "const": "b" },
                            "shared": { "type": "string" },
                            "ratio": { "type": "number", "format": "float" }
                        }
                    }
                ]
            }
        }
    });

    let allow = ty_from_schema(&schema, &SchemaDeriveOptions::new().allow_floats());
    assert_eq!(
        allow.floats,
        FloatPolicy::Allow {
            width: FloatWidth::F64
        }
    );
    let expected_paths = vec![
        "/bare_float_enum",
        "/clamped_num",
        "/failed_union/ratio",
        "/mixed_obj/*",
        "/multi_type/scale",
        "/num_enum",
        "/pair/1",
        "/weights/*",
    ];
    assert_eq!(allow.float_paths, expected_paths);
    check_valid_doc(allow.ty.clone(), allow.floats);

    let Ty::Struct(st) = allow.ty else {
        panic!("expected struct");
    };
    assert_eq!(st.fields["mixed_obj"].ty, Ty::Any);
    assert_eq!(st.fields["clamped_num"].ty, Ty::Any);
    assert_eq!(st.fields["num_enum"].ty, Ty::Any);
    assert_eq!(st.fields["multi_type"].ty, Ty::Any);

    let disallow = ty_from_schema(&schema, &SchemaDeriveOptions::new().disallow_floats());
    let paths = disallow.into_strict_int().expect_err("must report floats");
    assert_eq!(paths, expected_paths);
}

#[test]
fn optional_discriminator_union_falls_back_to_any() {
    let schema = json!({
        "anyOf": [
            {
                "type": "object",
                "properties": {
                    "kind": { "const": "a" },
                    "v": { "type": "integer", "format": "uint8" }
                }
            },
            {
                "type": "object",
                "required": ["kind"],
                "properties": {
                    "kind": { "const": "b" },
                    "w": { "type": "boolean" }
                }
            }
        ]
    });
    let derived = ty_from_schema(&schema, &SchemaDeriveOptions::new().disallow_floats());
    assert_eq!(derived.ty, Ty::Any);
}

#[test]
fn opaque_marker_honored_on_ref_with_properties_and_union_branches() {
    let schema = json!({
        "$defs": {
            "OpaqueDef": {
                "type": "object",
                "x-game-opaque": true,
                "properties": {
                    "weight": { "type": "number", "format": "float" }
                }
            }
        },
        "type": "object",
        "properties": {
            "ref_ext": {
                "type": "object",
                "$ref": "#/$defs/OpaqueDef",
                "properties": {
                    "extra": { "type": "integer" }
                }
            },
            "union_with_opaque": {
                "oneOf": [
                    {
                        "type": "object",
                        "x-game-opaque": true,
                        "required": ["kind"],
                        "properties": {
                            "kind": { "const": "raw" },
                            "gain": { "type": "number", "format": "float" }
                        }
                    },
                    {
                        "type": "object",
                        "required": ["kind"],
                        "properties": {
                            "kind": { "const": "plain" },
                            "flag": { "type": "boolean" }
                        }
                    }
                ]
            }
        }
    });

    let derived = ty_from_schema(
        &schema,
        &SchemaDeriveOptions::new()
            .allow_floats()
            .with_opaque_marker("x-game-opaque"),
    );
    assert_eq!(
        derived.floats,
        FloatPolicy::Allow {
            width: FloatWidth::F32
        }
    );
    assert_eq!(
        derived.float_paths,
        vec!["/ref_ext/weight", "/union_with_opaque/gain"]
    );
    let Ty::Struct(st) = derived.ty else {
        panic!("expected struct");
    };
    assert_eq!(st.fields["ref_ext"].ty, Ty::Any);
    assert_eq!(st.fields["union_with_opaque"].ty, Ty::Any);
}

#[test]
fn integer_bounds_handle_decimals_fractions_exclusives_and_u64() {
    let schema = json!({
        "type": "object",
        "properties": {
            "decimal_bounds": { "type": "integer", "minimum": 1.0, "maximum": 3.9 },
            "frac_min": { "type": "integer", "minimum": 1.2, "maximum": 4.8 },
            "neg_frac": { "type": "integer", "minimum": -3.8, "maximum": -1.2 },
            "exclusive": { "type": "integer", "exclusiveMinimum": 1.0, "exclusiveMaximum": 4.0 },
            "u64_max": { "type": "integer", "minimum": 0, "maximum": 18_446_744_073_709_551_615_u64 },
            "above_safe": { "type": "integer", "minimum": 10_000_000_000_000_000_000_u64 },
            "empty_frac": { "type": "integer", "minimum": 1.2, "maximum": 1.8 }
        }
    });

    let derived = ty_from_schema(&schema, &SchemaDeriveOptions::new().disallow_floats());
    assert!(derived.float_paths.is_empty());
    check_valid_doc(derived.ty.clone(), derived.floats);

    let Ty::Struct(st) = derived.ty else {
        panic!("expected struct");
    };
    assert_eq!(st.fields["decimal_bounds"].ty, Ty::Int { min: 1, max: 3 });
    assert_eq!(st.fields["frac_min"].ty, Ty::Int { min: 2, max: 4 });
    assert_eq!(st.fields["neg_frac"].ty, Ty::Int { min: -3, max: -2 });
    assert_eq!(st.fields["exclusive"].ty, Ty::Int { min: 2, max: 3 });
    assert_eq!(
        st.fields["u64_max"].ty,
        Ty::Int {
            min: 0,
            max: SAFE_INT
        }
    );
    assert_eq!(st.fields["above_safe"].ty, Ty::Any);
    assert_eq!(st.fields["empty_frac"].ty, Ty::Any);
}

#[test]
fn handles_sibling_constraints_open_ref_overlapping_props_opaque_const_and_format_override() {
    let schema = json!({
        "$defs": {
            "BaseStruct": {
                "type": "object",
                "required": ["id"],
                "properties": {
                    "id": { "type": "integer", "format": "uint16" },
                    "gain": { "type": "number", "format": "float" }
                }
            }
        },
        "type": "object",
        "properties": {
            "sibling_anyof_num": {
                "type": "number",
                "anyOf": [{ "minimum": 0 }, { "maximum": -1 }]
            },
            "open_ref": {
                "$ref": "#/$defs/BaseStruct",
                "additionalProperties": { "type": "number" }
            },
            "overlapping_ref": {
                "type": "object",
                "$ref": "#/$defs/BaseStruct",
                "properties": {
                    "gain": { "minimum": 0 }
                }
            },
            "opaque_const_enum": {
                "oneOf": [
                    { "const": "a", "x-game-opaque": true },
                    { "const": "b" }
                ]
            },
            "override_format": {
                "type": "integer",
                "format": "uint8",
                "minimum": 300,
                "maximum": 400
            }
        }
    });

    let derived = ty_from_schema(
        &schema,
        &SchemaDeriveOptions::new()
            .allow_floats()
            .with_opaque_marker("x-game-opaque"),
    );
    assert_eq!(
        derived.floats,
        FloatPolicy::Allow {
            width: FloatWidth::F64
        }
    );
    assert!(
        derived
            .float_paths
            .contains(&"/sibling_anyof_num".to_owned()),
        "paths: {:?}",
        derived.float_paths
    );
    assert!(
        derived.float_paths.contains(&"/open_ref/*".to_owned()),
        "paths: {:?}",
        derived.float_paths
    );
    assert!(
        derived
            .float_paths
            .contains(&"/overlapping_ref/gain".to_owned()),
        "paths: {:?}",
        derived.float_paths
    );
    check_valid_doc(derived.ty.clone(), derived.floats);

    let Ty::Struct(st) = derived.ty else {
        panic!("expected struct");
    };
    assert_eq!(st.fields["sibling_anyof_num"].ty, Ty::Any);
    assert_eq!(st.fields["open_ref"].ty, Ty::Any);
    assert_eq!(st.fields["overlapping_ref"].ty, Ty::Any);
    assert_eq!(st.fields["opaque_const_enum"].ty, Ty::Any);
    assert_eq!(
        st.fields["override_format"].ty,
        Ty::Int { min: 300, max: 400 }
    );
}

#[test]
fn handles_nullable_combinator_sibling_type_both_anyof_oneof_and_indirect_ref_overlap() {
    let schema = json!({
        "$defs": {
            "Inner": {
                "type": "object",
                "properties": {
                    "gain": { "type": "number", "format": "float" }
                }
            },
            "Middle": {
                "type": "object",
                "$ref": "#/$defs/Inner",
                "properties": {
                    "id": { "type": "integer", "format": "uint8" }
                }
            },
            "AllOfMiddle": {
                "type": "object",
                "allOf": [{ "$ref": "#/$defs/Inner" }]
            }
        },
        "type": "object",
        "properties": {
            "nullable_num_anyof": {
                "type": ["number", "null"],
                "anyOf": [{ "minimum": 0 }, { "type": "null" }]
            },
            "both_anyof_oneof": {
                "anyOf": [{ "type": "integer" }],
                "oneOf": [{ "type": "number", "format": "float" }]
            },
            "allof_with_ref": {
                "$ref": "#/$defs/Inner",
                "allOf": [{ "type": "object" }]
            },
            "indirect_overlap": {
                "type": "object",
                "$ref": "#/$defs/Middle",
                "properties": {
                    "gain": { "minimum": 0 }
                }
            },
            "ref_combinator_chain": {
                "type": "object",
                "$ref": "#/$defs/AllOfMiddle",
                "properties": {
                    "gain": { "minimum": 0 }
                }
            },
            "contains_num": {
                "type": "array",
                "contains": { "type": "number" }
            }
        }
    });

    let allow = ty_from_schema(&schema, &SchemaDeriveOptions::new().allow_floats());
    assert_eq!(
        allow.floats,
        FloatPolicy::Allow {
            width: FloatWidth::F64
        }
    );
    assert_eq!(
        allow.float_paths,
        vec![
            "/allof_with_ref/gain",
            "/both_anyof_oneof",
            "/contains_num/*",
            "/indirect_overlap/gain",
            "/nullable_num_anyof",
            "/ref_combinator_chain/gain",
        ]
    );
    check_valid_doc(allow.ty.clone(), allow.floats);

    let Ty::Struct(st) = allow.ty else {
        panic!("expected struct");
    };
    assert_eq!(st.fields["nullable_num_anyof"].ty, Ty::Any);
    assert_eq!(st.fields["both_anyof_oneof"].ty, Ty::Any);
    assert_eq!(st.fields["allof_with_ref"].ty, Ty::Any);
    assert_eq!(st.fields["indirect_overlap"].ty, Ty::Any);
    assert_eq!(st.fields["ref_combinator_chain"].ty, Ty::Any);
    assert_eq!(st.fields["contains_num"].ty, Ty::Any);

    let strict = ty_from_schema(&schema, &SchemaDeriveOptions::new().disallow_floats());
    assert_eq!(
        strict.into_strict_int().expect_err("must reject floats"),
        vec![
            "/allof_with_ref/gain",
            "/both_anyof_oneof",
            "/contains_num/*",
            "/indirect_overlap/gain",
            "/nullable_num_anyof",
            "/ref_combinator_chain/gain",
        ]
    );
}

#[test]
fn union_ty_merges_compatible_views_and_rejects_conflicts() {
    let a = Ty::Struct(StructTy::of(vec![
        ("id", FieldDef::req(Ty::Int { min: 0, max: 255 })),
        ("opt", FieldDef::opt(Ty::Bool)),
        (
            "items",
            FieldDef::req(Ty::List {
                item: Box::new(Ty::Any),
                max_items: 16,
            }),
        ),
        ("only_a", FieldDef::opt(Ty::Bool)),
    ]));
    let b = Ty::Struct(StructTy::of(vec![
        ("id", FieldDef::req(Ty::Int { min: 0, max: 255 })),
        ("opt", FieldDef::req(Ty::Nullable(Box::new(Ty::Bool)))),
        (
            "items",
            FieldDef::req(Ty::List {
                item: Box::new(Ty::Int { min: 0, max: 10 }),
                max_items: 8,
            }),
        ),
        ("only_b", FieldDef::req(Ty::Bool)),
    ]));

    let merged = union_ty(a, b).expect("compatible views merge");
    check_valid_doc(merged.clone(), FloatPolicy::Disallow);
    let Ty::Struct(st) = merged else {
        panic!("expected struct");
    };
    assert!(st.fields["opt"].required);
    assert_eq!(st.fields["opt"].ty, Ty::Nullable(Box::new(Ty::Bool)));
    assert_eq!(
        st.fields["items"].ty,
        Ty::List {
            item: Box::new(Ty::Int { min: 0, max: 10 }),
            max_items: 8
        }
    );
    assert!(st.fields.contains_key("only_a"));
    assert!(st.fields.contains_key("only_b"));

    // Type mismatch reports nested field path.
    let bad_a = Ty::Struct(StructTy::of(vec![(
        "nested",
        FieldDef::req(Ty::Struct(StructTy::of(vec![(
            "x",
            FieldDef::req(Ty::Bool),
        )]))),
    )]));
    let bad_b = Ty::Struct(StructTy::of(vec![(
        "nested",
        FieldDef::req(Ty::Struct(StructTy::of(vec![(
            "x",
            FieldDef::req(Ty::Int { min: 0, max: 1 }),
        )]))),
    )]));
    let err = union_ty(bad_a, bad_b).expect_err("type conflict must error");
    assert_eq!(err.path, vec!["nested", "x"]);
    assert!(err.to_string().starts_with("`nested`: `x`: "));

    // Access mismatch is rejected.
    let ro = Ty::Struct(StructTy::of(vec![(
        "x",
        FieldDef::req(Ty::Bool).read_only(),
    )]));
    let rw = Ty::Struct(StructTy::of(vec![("x", FieldDef::req(Ty::Bool))]));
    assert!(union_ty(ro, rw).is_err());

    // Default mismatch is rejected.
    let d1 = Ty::Struct(StructTy::of(vec![(
        "x",
        FieldDef::opt(Ty::Bool).with_default(Value::Bool(true)),
    )]));
    let d2 = Ty::Struct(StructTy::of(vec![(
        "x",
        FieldDef::opt(Ty::Bool).with_default(Value::Bool(false)),
    )]));
    assert!(union_ty(d1, d2).is_err());
}
