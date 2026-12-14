//! Typed decoding of mounted family members and overlays.

use super::*;

#[derive(Debug, Deserialize, PartialEq)]
#[serde(tag = "kind", rename_all = "snake_case")]
enum DecodedReward {
    Gold { amount: i64 },
    Item { id: String },
}

#[derive(Debug, Deserialize, PartialEq)]
struct DecodedEntry {
    id: i64,
    label: String,
}

#[derive(Debug, Deserialize, PartialEq)]
struct DecodedMapRow {
    label: String,
}

#[derive(Debug, Deserialize, PartialEq)]
struct DecodedMap {
    name: String,
    count: i64,
    #[serde(default)]
    ratio: Option<f64>,
    #[serde(default)]
    scale: Option<f64>,
    tags: Vec<i64>,
    entries: Vec<DecodedEntry>,
    by_id: BTreeMap<u16, DecodedMapRow>,
    reward: DecodedReward,
    opaque: Value,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
#[allow(dead_code)]
struct StrictNoExtras {
    name: String,
    count: i64,
}

#[test]
fn decode_as_preserves_wire_semantics_across_compact_overlays_and_errors() {
    let keyed_table = TableSpec {
        name: None,
        key: KeyTy::int(3),
        encoding: Encoding::KeyedArray {
            key_fields: vec!["id".into()],
            order: Order::Stable,
        },
        rows: Rows::Uniform(Ty::Struct(StructTy::of(vec![(
            "label",
            FieldDef::req(Ty::Str {
                max_chars: 16,
                charset: None,
            }),
        )]))),
        add: true,
        delete: true,
        min_rows: 0,
        max_rows: None,
    };
    let map_table = TableSpec {
        name: None,
        key: KeyTy::int(3),
        encoding: Encoding::MapObject,
        rows: Rows::Uniform(Ty::Struct(StructTy::of(vec![(
            "label",
            FieldDef::req(Ty::Str {
                max_chars: 16,
                charset: None,
            }),
        )]))),
        add: true,
        delete: true,
        min_rows: 0,
        max_rows: None,
    };
    let reward = UnionTy {
        kind_field: "kind".into(),
        variants: BTreeMap::from([
            (
                "gold".into(),
                StructTy::of(vec![(
                    "amount",
                    FieldDef::req(Ty::Int { min: 0, max: 1000 }),
                )]),
            ),
            (
                "item".into(),
                StructTy::of(vec![(
                    "id",
                    FieldDef::req(Ty::Str {
                        max_chars: 16,
                        charset: None,
                    }),
                )]),
            ),
        ]),
    };
    let make_spec = |floats: FloatPolicy, compact: bool| {
        let mut fields = vec![
            (
                "name",
                FieldDef::req(Ty::Str {
                    max_chars: 16,
                    charset: None,
                }),
            ),
            (
                "count",
                FieldDef::req(Ty::Int {
                    min: -100,
                    max: 100,
                }),
            ),
            (
                "tags",
                FieldDef::req(Ty::Set(Box::new(Ty::Int { min: 0, max: 100 }))),
            ),
            (
                "entries",
                FieldDef::req(Ty::Table(Box::new(keyed_table.clone()))),
            ),
            (
                "by_id",
                FieldDef::req(Ty::Table(Box::new(map_table.clone()))),
            ),
            ("reward", FieldDef::req(Ty::Union(reward.clone()))),
            ("opaque", FieldDef::req(Ty::Any)),
        ];
        if let FloatPolicy::Allow { width } = floats {
            let bound = match width {
                FloatWidth::F32 => 1e6,
                FloatWidth::F64 => 1e308,
            };
            fields.push((
                "ratio",
                FieldDef::req(Ty::Float {
                    min: -bound,
                    max: bound,
                }),
            ));
            fields.push((
                "scale",
                FieldDef::opt(Ty::Float {
                    min: -bound,
                    max: bound,
                }),
            ));
        }
        let doc = DocSpec {
            root: Ty::Struct(StructTy::of(fields)),
            floats,
            layout: Layout::File,
            extras: Extras::KeepFromRoot,
        };
        let pack = PackSpec {
            docs: BTreeMap::from([("maps".into(), doc)]),
            budgets: Vec::new(),
        };
        let b = ContentSpec::builder(pack)
            .each_file("maps", "maps", "json")
            .open_family("maps");
        if compact { b.compact("maps") } else { b }
            .build()
            .expect("spec")
    };

    let depth_126 = format!("{}{}", "[".repeat(126), "]".repeat(126));
    let float_doc = format!(
        r#"{{
  "name": "float_map",
  "count": 12.0,
  "ratio": -0.0,
  "scale": 0.123456789012345,
  "tags": [30.0, 5, 12],
  "entries": [
    {{"id": 9.0, "label": "nine", "_row_extra": 1.0000000000000002}},
    {{"id": 2, "label": "two"}}
  ],
  "by_id": {{"10": {{"label": "ten"}}, "2": {{"label": "two"}}}},
  "reward": {{"kind": "gold", "amount": 50.0}},
  "opaque": {{
    "neg_zero_int": -0,
    "neg_zero_float": -0.0,
    "int_one": 1,
    "float_one": 1.0,
    "subnormal": 5e-324,
    "max_f64": 1.7976931348623157e308,
    "min_i64": -9223372036854775808,
    "max_u64": 18446744073709551615,
    "deep": {depth_126}
  }},
  "_root_extra": true
}}"#
    );
    let strict_doc = r#"{
  "name": "strict_map",
  "count": -0,
  "tags": [9, 1, 4],
  "entries": [{"id": 7, "label": "seven"}, {"id": 3, "label": "three"}],
  "by_id": {"10": {"label": "ten"}, "2": {"label": "two"}},
  "reward": {"kind": "item", "id": "sword"},
  "opaque": {"zero": -0, "min_i64": -9223372036854775808, "max_u64": 18446744073709551615},
  "_root_extra": [1, 2]
}"#;

    for (floats, body) in [
        (
            FloatPolicy::Allow {
                width: FloatWidth::F64,
            },
            float_doc.as_str(),
        ),
        (
            FloatPolicy::Allow {
                width: FloatWidth::F32,
            },
            float_doc.as_str(),
        ),
        (FloatPolicy::Disallow, strict_doc),
    ] {
        let root_src = MemorySource::new("root")
            .with("mod.json", manifest("base", "base", json!({})))
            .with("maps/a.json", body)
            .with("maps/b.json", body);
        let patch_src = overlay(
            "mod1",
            json!({}),
            &[
                (
                    "patches/maps/b.json",
                    if floats.allows_floats() {
                        r#"{"count": 77, "reward": {"kind": "item", "id": "gem"}, "entries": {"$delete": [2]}, "tags": {"$remove": [5]}}"#
                    } else {
                        r#"{"count": 77, "reward": {"kind": "gold", "amount": 99}, "entries": {"$delete": [3]}, "tags": {"$remove": [1]}}"#
                    },
                ),
                (
                    "patches/maps/added.json",
                    if floats.allows_floats() {
                        r#"{"name":"added","count":1,"ratio":0.5,"tags":[2,1],"entries":[],"by_id":{},"reward":{"kind":"gold","amount":3},"opaque":{"ok":true}}"#
                    } else {
                        r#"{"name":"added","count":1,"tags":[2,1],"entries":[],"by_id":{},"reward":{"kind":"gold","amount":3},"opaque":{"ok":true}}"#
                    },
                ),
            ],
        );

        let mut s_plain = SourceMap::new();
        let r_plain = open(root_src.clone(), &mut s_plain);
        let p_plain = open(patch_src.clone(), &mut s_plain);
        let plain = load(
            &make_spec(floats, false),
            &[&r_plain, &p_plain],
            &LoadOptions::default(),
            &mut s_plain,
        )
        .expect("plain loads");

        let mut s_compact = SourceMap::new();
        let r_compact = open(root_src, &mut s_compact);
        let p_compact = open(patch_src, &mut s_compact);
        let compact = load(
            &make_spec(floats, true),
            &[&r_compact, &p_compact],
            &LoadOptions::default(),
            &mut s_compact,
        )
        .expect("compact loads");

        for name in ["maps/a.json", "maps/b.json", "maps/added.json"] {
            let from_compact: DecodedMap = compact.decode_as(name).expect("compact decode_as");
            let from_plain: DecodedMap = plain.decode_as(name).expect("plain decode_as");
            let Some(DocWire::File(plain_wire)) = plain.value(name) else {
                panic!("wire");
            };
            let via_value: DecodedMap = serde_json::from_value(plain_wire.clone()).expect("value");
            assert_eq!(from_compact, via_value, "{floats:?} {name}");
            assert_eq!(from_plain, via_value, "{floats:?} {name}");

            // Direct Value decoding (including depth-128!) agrees exactly.
            let compact_val: Value = compact.decode_as(name).expect("decode_as Value");
            assert_eq!(compact_val, plain_wire, "{floats:?} {name} Value");

            if name == "maps/a.json" {
                assert_eq!(
                    from_compact.tags,
                    if floats.allows_floats() {
                        vec![5, 12, 30]
                    } else {
                        vec![1, 4, 9]
                    }
                );
                assert_eq!(
                    from_compact
                        .entries
                        .iter()
                        .map(|e| e.id)
                        .collect::<Vec<_>>(),
                    if floats.allows_floats() {
                        vec![9, 2]
                    } else {
                        vec![7, 3]
                    }
                );
                if let FloatPolicy::Allow { width } = floats {
                    assert_eq!(from_compact.count, 12);
                    assert_eq!(
                        from_compact.ratio.unwrap().to_bits(),
                        0.0_f64.to_bits(),
                        "canonicalized -0.0 -> +0.0"
                    );
                    let expected_scale = match width {
                        FloatWidth::F32 => 0.12345679_f64,
                        FloatWidth::F64 => 0.123456789012345_f64,
                    };
                    assert_eq!(
                        from_compact.scale.unwrap().to_bits(),
                        expected_scale.to_bits()
                    );
                    assert_eq!(
                        from_compact.opaque["neg_zero_float"]
                            .as_f64()
                            .unwrap()
                            .to_bits(),
                        (-0.0_f64).to_bits()
                    );
                    assert_eq!(
                        from_compact.opaque["subnormal"].as_f64().unwrap().to_bits(),
                        (5e-324_f64).to_bits()
                    );
                }
            }
        }

        // `deny_unknown_fields` fails identically on compact and plain when extras exist.
        for content in [&compact, &plain] {
            let err = content
                .decode_as::<StrictNoExtras>("maps/a.json")
                .expect_err("deny_unknown_fields");
            assert!(
                matches!(
                    *err.kind,
                    KitPackErrorKind::Decode(DecodeErrorKind::Custom(_))
                ),
                "{err:?}"
            );
        }
    }

    // Error behavior: unknown doc, pending lazy doc, merged dir, and type mismatch.
    let mut sources = SourceMap::new();
    let root = open(root_source(), &mut sources);
    let mut content = load(
        &content_spec(),
        &[&root],
        &LoadOptions::default(),
        &mut sources,
    )
    .expect("loads");
    assert!(matches!(
        *content
            .decode_as::<Value>("maps/missing.json")
            .unwrap_err()
            .kind,
        KitPackErrorKind::UnknownDoc { .. }
    ));
    assert!(matches!(
        *content
            .decode_as::<Value>("maps/cave.json")
            .unwrap_err()
            .kind,
        KitPackErrorKind::UnknownDoc { .. }
    ));
    assert!(matches!(
        *content.decode_as::<Value>("dialogue").unwrap_err().kind,
        KitPackErrorKind::Decode(DecodeErrorKind::InvalidType { .. })
    ));
    content
        .doc("maps/cave.json", &mut sources)
        .expect("compose lazy");
    let cave: Value = content.decode_as("maps/cave.json").expect("now composed");
    assert_eq!(cave["name"], json!("cave"));
    assert!(matches!(
        *content
            .decode_as::<Vec<u8>>("maps/cave.json")
            .unwrap_err()
            .kind,
        KitPackErrorKind::Decode(DecodeErrorKind::Custom(_))
    ));

    // Mount validation still rejects duplicate JSON keys, duplicate set elements, and duplicate table keys.
    for (bad_body, label) in [
        (
            r#"{"name":"dup","name":"dup2","count":1,"tags":[],"entries":[],"by_id":{},"reward":{"kind":"gold","amount":1},"opaque":null}"#,
            "duplicate JSON key",
        ),
        (
            r#"{"name":"dup_set","count":1,"tags":[2,2],"entries":[],"by_id":{},"reward":{"kind":"gold","amount":1},"opaque":null}"#,
            "duplicate set element",
        ),
        (
            r#"{"name":"dup_tbl","count":1,"tags":[],"entries":[{"id":1,"label":"a"},{"id":1,"label":"b"}],"by_id":{},"reward":{"kind":"gold","amount":1},"opaque":null}"#,
            "duplicate table key",
        ),
    ] {
        let mut s = SourceMap::new();
        let src = MemorySource::new("root")
            .with("mod.json", manifest("base", "base", json!({})))
            .with("maps/bad.json", bad_body);
        let pack = open(src, &mut s);
        assert!(
            load(
                &make_spec(FloatPolicy::Disallow, true),
                &[&pack],
                &LoadOptions::default(),
                &mut s,
            )
            .is_err(),
            "compact mount must still reject {label}"
        );
    }
}

#[test]
fn compact_f32_rounding_past_bound_keeps_raw_base_for_get_and_reload() {
    #[derive(Debug, Deserialize, PartialEq)]
    struct EdgeDoc {
        x: f64,
        label: String,
    }

    let doc = DocSpec {
        root: Ty::Struct(StructTy::of(vec![
            (
                "x",
                FieldDef::req(Ty::Float {
                    min: 0.0,
                    max: 0.99999999,
                }),
            ),
            (
                "label",
                FieldDef::req(Ty::Str {
                    max_chars: 16,
                    charset: None,
                }),
            ),
        ])),
        floats: FloatPolicy::Allow {
            width: FloatWidth::F32,
        },
        layout: Layout::File,
        extras: Extras::Refuse,
    };
    let spec = ContentSpec::builder(PackSpec {
        docs: BTreeMap::from([("maps".into(), doc)]),
        budgets: Vec::new(),
    })
    .each_file("maps", "maps", "json")
    .compact("maps")
    .build()
    .expect("spec");

    let root_mem = MemorySource::new("root")
        .with("mod.json", manifest("base", "base", json!({})))
        .with("maps/edge.json", r#"{"x": 0.99999998, "label": "orig"}"#);
    let root_src = Arc::new(CountingMutableSource::from_memory(&root_mem));
    let mod_mem = overlay("tweaks", json!({}), &[]);
    let mod_src = Arc::new(CountingMutableSource::from_memory(&mod_mem));

    let mut sources = SourceMap::new();
    let root = open_pack::<TestExt>(root_src.clone(), &mut sources).expect("root");
    let tweaks = open_pack::<TestExt>(mod_src.clone(), &mut sources).expect("mod");
    let mut content = load(
        &spec,
        &[&root, &tweaks],
        &LoadOptions::default(),
        &mut sources,
    )
    .expect("loads");

    // Silently remove the source file to prove zero rereads.
    root_src.remove("maps/edge.json");

    let decoded: EdgeDoc = content.decode_as("maps/edge.json").expect("decode_as");
    assert_eq!(
        decoded,
        EdgeDoc {
            x: 1.0,
            label: "orig".into()
        }
    );
    let Some(DocWire::File(val)) = content.value("maps/edge.json") else {
        panic!("value");
    };
    assert_eq!(val["x"], json!(1.0));
    assert!(content.get("maps/edge.json").is_some());
    assert_eq!(root_src.read_count("maps/edge.json"), 1);

    // Reloading an overlay patch onto `maps/edge.json` must succeed using the
    // preserved raw base (`0.99999998`), never failing with OutOfRange.
    mod_src.set("patches/maps/edge.json", r#"{"label": "patched"}"#);
    let patch_path = RelPath::parse("patches/maps/edge.json").unwrap();
    let reloaded = content
        .reload(&tweaks.manifest.id, &patch_path, &mut sources)
        .expect("reload onto raw base");
    assert_eq!(reloaded, Reloaded::Recomposed("maps/edge.json".into()));
    assert_eq!(root_src.read_count("maps/edge.json"), 1);

    let patched: EdgeDoc = content
        .decode_as("maps/edge.json")
        .expect("patched decode_as");
    assert_eq!(
        patched,
        EdgeDoc {
            x: 1.0,
            label: "patched".into()
        }
    );
}
