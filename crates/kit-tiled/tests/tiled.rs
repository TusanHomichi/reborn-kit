//! Unit and property tests for `kit-tiled`.

use std::borrow::Cow;

use kit_tiled::{
    PropertyError, TILED_EDITOR_VERSION, TILED_FLIP_ALL, TILED_FLIP_D, TILED_FLIP_H, TILED_FLIP_V,
    TILED_VERSION, TileLayerDataError, TileLayerRef, TiledLayerData, TiledProperty,
    decode_tilelayer_data, default_compressionlevel, default_map_type, default_orientation,
    default_renderorder, default_tiledversion, default_version, find_prop, get_bool_prop,
    get_str_prop, prop_bool, prop_int, prop_str,
};
use proptest::prelude::*;
use serde_json::{Value, json};

#[test]
fn format_constants_and_defaults_match_tiled_1_10() {
    assert_eq!(TILED_VERSION, "1.10");
    assert_eq!(TILED_EDITOR_VERSION, "1.10.2");
    assert_eq!(TILED_FLIP_H, 0x8000_0000);
    assert_eq!(TILED_FLIP_V, 0x4000_0000);
    assert_eq!(TILED_FLIP_D, 0x2000_0000);
    assert_eq!(TILED_FLIP_ALL, 0xF000_0000);
    assert_eq!(TILED_FLIP_H | TILED_FLIP_V | TILED_FLIP_D, 0xE000_0000);
    assert_eq!(TILED_FLIP_ALL & !0x1000_0000, 0xE000_0000);

    assert_eq!(default_map_type(), "map");
    assert_eq!(default_version(), TILED_VERSION);
    assert_eq!(default_tiledversion(), TILED_EDITOR_VERSION);
    assert_eq!(default_orientation(), "orthogonal");
    assert_eq!(default_renderorder(), "right-down");
    assert_eq!(default_compressionlevel(), -1);
}

#[test]
fn tiled_property_wire_format_constructors_and_omitted_type_default() {
    let owned_val = String::from("town");
    let p_str = prop_str("role", &owned_val);
    let p_int = prop_int("z_order", -10);
    let p_bool = prop_bool("solid", true);

    assert_eq!(
        serde_json::to_string(&p_str).unwrap(),
        r#"{"name":"role","type":"string","value":"town"}"#
    );
    assert_eq!(
        serde_json::to_string(&p_int).unwrap(),
        r#"{"name":"z_order","type":"int","value":-10}"#
    );
    assert_eq!(
        serde_json::to_string(&p_bool).unwrap(),
        r#"{"name":"solid","type":"bool","value":true}"#
    );

    // Omitted `type` defaults to `"string"`, preserving Tiled's JSON default.
    let omitted: TiledProperty = serde_json::from_str(r#"{"name":"label","value":"ok"}"#).unwrap();
    assert_eq!(omitted.name, "label");
    assert_eq!(omitted.property_type, "string");
    assert_eq!(omitted.value, Value::String("ok".to_owned()));

    // Omitted `type` still deserializes non-string JSON values so typed lookup can reject them.
    let omitted_int: TiledProperty = serde_json::from_str(r#"{"name":"role","value":1}"#).unwrap();
    assert_eq!(omitted_int.property_type, "string");
    assert_eq!(omitted_int.value, json!(1));

    // `Eq` works across nested JSON values and extreme i64 endpoints.
    let min_int = prop_int("min", i64::MIN);
    let max_int = prop_int("max", i64::MAX);
    assert_eq!(
        serde_json::from_str::<TiledProperty>(&serde_json::to_string(&min_int).unwrap()).unwrap(),
        min_int
    );
    assert_eq!(
        serde_json::from_str::<TiledProperty>(&serde_json::to_string(&max_int).unwrap()).unwrap(),
        max_int
    );
    let nested = TiledProperty {
        name: "meta".to_owned(),
        property_type: "object".to_owned(),
        value: json!({"a": [1, true, null]}),
    };
    assert_eq!(nested, nested.clone());
}

#[test]
fn property_lookups_reject_duplicates_before_type_mismatch() {
    let props = vec![
        prop_str("name", "gate"),
        prop_bool("enabled", false),
        prop_int("count", 3),
        prop_str("dup_adj", "a"),
        prop_str("dup_adj", "b"),
        prop_int("dup_non_adj_bad_type", 1),
        prop_str("separator", "x"),
        prop_str("dup_non_adj_bad_type", "valid"),
    ];

    assert_eq!(find_prop(&props, "missing"), Ok(None));
    assert_eq!(get_str_prop(&props, "missing"), Ok(None));
    assert_eq!(get_bool_prop(&props, "missing"), Ok(None));

    assert_eq!(find_prop(&props, "name"), Ok(Some(&props[0])));
    assert_eq!(get_str_prop(&props, "name"), Ok(Some("gate")));
    assert_eq!(get_bool_prop(&props, "enabled"), Ok(Some(false)));

    assert_eq!(
        get_str_prop(&props, "enabled"),
        Err(PropertyError::WrongType { expected: "string" })
    );
    assert_eq!(
        get_str_prop(&props, "count"),
        Err(PropertyError::WrongType { expected: "string" })
    );
    assert_eq!(
        get_bool_prop(&props, "name"),
        Err(PropertyError::WrongType { expected: "bool" })
    );
    assert_eq!(
        get_bool_prop(&props, "count"),
        Err(PropertyError::WrongType { expected: "bool" })
    );

    assert_eq!(find_prop(&props, "dup_adj"), Err(PropertyError::Duplicate));
    assert_eq!(
        get_str_prop(&props, "dup_adj"),
        Err(PropertyError::Duplicate)
    );
    assert_eq!(
        get_str_prop(&props, "dup_non_adj_bad_type"),
        Err(PropertyError::Duplicate)
    );
    assert_eq!(
        get_bool_prop(&props, "dup_non_adj_bad_type"),
        Err(PropertyError::Duplicate)
    );
}

#[test]
fn tiled_layer_data_wire_format_round_trips() {
    let arr = TiledLayerData::Array(vec![0, 1, TILED_FLIP_H | 5, u32::MAX]);
    let arr_json = serde_json::to_string(&arr).unwrap();
    assert_eq!(arr_json, "[0,1,2147483653,4294967295]");
    assert_eq!(
        serde_json::from_str::<TiledLayerData>(&arr_json).unwrap(),
        arr
    );

    let enc = TiledLayerData::Encoded("1,2,3,4".to_owned());
    let enc_json = serde_json::to_string(&enc).unwrap();
    assert_eq!(enc_json, r#""1,2,3,4""#);
    assert_eq!(
        serde_json::from_str::<TiledLayerData>(&enc_json).unwrap(),
        enc
    );

    assert!(serde_json::from_str::<TiledLayerData>("[-1]").is_err());
    assert!(serde_json::from_str::<TiledLayerData>("123").is_err());
    assert!(serde_json::from_str::<TiledLayerData>("{}").is_err());
}

#[test]
fn decode_tilelayer_data_enforces_exact_check_priority_order() {
    let bad_csv = TiledLayerData::Encoded("bad".to_owned());

    // 1. encoding beats compression, width, height, missing data, length, bad token
    assert_eq!(
        decode_tilelayer_data(TileLayerRef {
            map_width: 2,
            map_height: 2,
            layer_width: Some(9),
            layer_height: Some(9),
            encoding: Some("base64"),
            compression: Some("zlib"),
            data: None,
        }),
        Err(TileLayerDataError::UnsupportedEncoding("base64".to_owned()))
    );

    // Empty string encoding is rejected (unlike None or Some("csv")).
    assert_eq!(
        decode_tilelayer_data(TileLayerRef {
            map_width: 1,
            map_height: 1,
            layer_width: None,
            layer_height: None,
            encoding: Some(""),
            compression: None,
            data: Some(&TiledLayerData::Array(vec![1])),
        }),
        Err(TileLayerDataError::UnsupportedEncoding(String::new()))
    );

    // 2. compression beats width, height, missing data
    assert_eq!(
        decode_tilelayer_data(TileLayerRef {
            map_width: 2,
            map_height: 2,
            layer_width: Some(9),
            layer_height: Some(9),
            encoding: Some("csv"),
            compression: Some("gzip"),
            data: None,
        }),
        Err(TileLayerDataError::UnsupportedCompression(
            "gzip".to_owned()
        ))
    );

    // 3. layer_width beats layer_height and missing data
    assert_eq!(
        decode_tilelayer_data(TileLayerRef {
            map_width: 2,
            map_height: 3,
            layer_width: Some(5),
            layer_height: Some(7),
            encoding: None,
            compression: Some(""),
            data: None,
        }),
        Err(TileLayerDataError::LayerWidthMismatch {
            expected: 2,
            actual: 5,
        })
    );

    // 4. layer_height beats missing data
    assert_eq!(
        decode_tilelayer_data(TileLayerRef {
            map_width: 2,
            map_height: 3,
            layer_width: Some(2),
            layer_height: Some(7),
            encoding: None,
            compression: Some(""),
            data: None,
        }),
        Err(TileLayerDataError::LayerHeightMismatch {
            expected: 3,
            actual: 7,
        })
    );

    // 5. missing data reports expected cell count
    assert_eq!(
        decode_tilelayer_data(TileLayerRef {
            map_width: 2,
            map_height: 3,
            layer_width: Some(2),
            layer_height: Some(3),
            encoding: None,
            compression: None,
            data: None,
        }),
        Err(TileLayerDataError::MissingData { expected: 6 })
    );

    // 6. length mismatch runs before CSV token parsing
    assert_eq!(
        decode_tilelayer_data(TileLayerRef {
            map_width: 2,
            map_height: 2,
            layer_width: Some(2),
            layer_height: Some(2),
            encoding: Some("csv"),
            compression: None,
            data: Some(&bad_csv),
        }),
        Err(TileLayerDataError::DataLengthMismatch {
            expected: 4,
            actual: 1,
        })
    );

    // 7. invalid CSV token when token count matches expected
    assert_eq!(
        decode_tilelayer_data(TileLayerRef {
            map_width: 1,
            map_height: 1,
            layer_width: Some(1),
            layer_height: Some(1),
            encoding: Some("csv"),
            compression: None,
            data: Some(&bad_csv),
        }),
        Err(TileLayerDataError::InvalidCsvGid {
            token: "bad".to_owned(),
        })
    );
}

#[test]
fn decode_tilelayer_data_handles_array_zero_copy_and_csv_edge_cases() {
    // Array returns Cow::Borrowed pointing directly at input slice.
    let arr_data = TiledLayerData::Array(vec![1, TILED_FLIP_H | 2, TILED_FLIP_V | 3, u32::MAX]);
    let decoded = decode_tilelayer_data(TileLayerRef {
        map_width: 2,
        map_height: 2,
        layer_width: Some(2),
        layer_height: Some(2),
        encoding: None,
        compression: Some(""),
        data: Some(&arr_data),
    })
    .unwrap();
    let TiledLayerData::Array(ref orig) = arr_data else {
        unreachable!()
    };
    assert!(matches!(decoded, Cow::Borrowed(_)));
    assert!(std::ptr::eq(decoded.as_ptr(), orig.as_ptr()));
    assert_eq!(&*decoded, orig.as_slice());

    // Encoded CSV with newlines, spaces, tabs, flip bits, and encoding: None.
    let csv_data =
        TiledLayerData::Encoded(" 1, 2147483650,\n\t1073741827, 4294967295 \n".to_owned());
    let decoded_csv = decode_tilelayer_data(TileLayerRef {
        map_width: 2,
        map_height: 2,
        layer_width: None,
        layer_height: None,
        encoding: None,
        compression: None,
        data: Some(&csv_data),
    })
    .unwrap();
    assert!(matches!(decoded_csv, Cow::Owned(_)));
    assert_eq!(
        &*decoded_csv,
        &[1, TILED_FLIP_H | 2, TILED_FLIP_V | 3, u32::MAX]
    );

    // 0x0 empty / whitespace CSV succeeds cleanly.
    let ws = TiledLayerData::Encoded(" \n\t ".to_owned());
    let empty = decode_tilelayer_data(TileLayerRef {
        map_width: 0,
        map_height: 0,
        layer_width: Some(0),
        layer_height: Some(0),
        encoding: Some("csv"),
        compression: None,
        data: Some(&ws),
    })
    .unwrap();
    assert!(empty.is_empty());

    // Malformed CSV tokens when token count matches expected.
    for (raw, expected_len, expected_token) in [
        ("1,2,3,", 4, ""),
        (",1,2,3", 4, ""),
        ("1,,3,4", 4, ""),
        ("1,-1,3,4", 4, "-1"),
        ("1,4294967296,3,4", 4, "4294967296"),
        ("1,0x10,3,4", 4, "0x10"),
    ] {
        let data = TiledLayerData::Encoded(raw.to_owned());
        assert_eq!(
            decode_tilelayer_data(TileLayerRef {
                map_width: expected_len,
                map_height: 1,
                layer_width: None,
                layer_height: None,
                encoding: Some("csv"),
                compression: None,
                data: Some(&data),
            }),
            Err(TileLayerDataError::InvalidCsvGid {
                token: expected_token.to_owned(),
            }),
            "raw={raw:?}"
        );
    }

    // Huge dimensions with short CSV fail closed before any allocation.
    let short = TiledLayerData::Encoded("1,2,3".to_owned());
    assert_eq!(
        decode_tilelayer_data(TileLayerRef {
            map_width: 65535,
            map_height: 65535,
            layer_width: Some(65535),
            layer_height: Some(65535),
            encoding: Some("csv"),
            compression: None,
            data: Some(&short),
        }),
        Err(TileLayerDataError::DataLengthMismatch {
            expected: 65535_usize * 65535_usize,
            actual: 3,
        })
    );
}

proptest! {
    #[test]
    fn csv_decode_matches_array_decode_for_any_u32_grid(
        w in 0u32..12,
        h in 0u32..12,
        values in proptest::collection::vec(any::<u32>(), 0..144),
    ) {
        let expected = (w as usize) * (h as usize);
        let grid: Vec<u32> = values.into_iter().chain(std::iter::repeat(0)).take(expected).collect();
        let csv = grid.iter().map(u32::to_string).collect::<Vec<_>>().join(", ");

        let arr_data = TiledLayerData::Array(grid.clone());
        let csv_data = TiledLayerData::Encoded(csv);

        let from_arr = decode_tilelayer_data(TileLayerRef {
            map_width: w,
            map_height: h,
            layer_width: Some(w),
            layer_height: Some(h),
            encoding: None,
            compression: None,
            data: Some(&arr_data),
        }).unwrap();
        let from_csv = decode_tilelayer_data(TileLayerRef {
            map_width: w,
            map_height: h,
            layer_width: Some(w),
            layer_height: Some(h),
            encoding: Some("csv"),
            compression: Some(""),
            data: Some(&csv_data),
        }).unwrap();

        prop_assert_eq!(&*from_arr, grid.as_slice());
        prop_assert_eq!(&*from_csv, grid.as_slice());
    }

    #[test]
    fn duplicate_property_name_always_errors_regardless_of_position(
        prefix in proptest::collection::vec("[a-z]{1,6}", 0..6),
        middle in proptest::collection::vec("[a-z]{1,6}", 0..6),
        suffix in proptest::collection::vec("[a-z]{1,6}", 0..6),
        target in "[A-Z]{1,6}",
        first_is_bool in any::<bool>(),
    ) {
        let mut props: Vec<TiledProperty> = prefix.into_iter().map(|n| prop_str(n, "v")).collect();
        props.push(if first_is_bool { prop_bool(&target, true) } else { prop_int(&target, 7) });
        props.extend(middle.into_iter().map(|n| prop_str(n, "v")));
        props.push(prop_str(&target, "second"));
        props.extend(suffix.into_iter().map(|n| prop_str(n, "v")));

        prop_assert_eq!(find_prop(&props, &target), Err(PropertyError::Duplicate));
        prop_assert_eq!(get_str_prop(&props, &target), Err(PropertyError::Duplicate));
        prop_assert_eq!(get_bool_prop(&props, &target), Err(PropertyError::Duplicate));
    }
}
