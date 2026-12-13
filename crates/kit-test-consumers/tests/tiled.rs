//! Two differently shaped engines sharing `kit-tiled` through its public API
//! while keeping their own map, layer, object, and property schemas.

use kit_tiled::{
    PropertyError, TILED_EDITOR_VERSION, TILED_FLIP_ALL, TILED_FLIP_D, TILED_FLIP_H, TILED_FLIP_V,
    TILED_VERSION, TileLayerDataError, TileLayerRef, TiledLayerData, TiledProperty,
    decode_tilelayer_data, default_compressionlevel, default_map_type, default_orientation,
    default_renderorder, default_tiledversion, default_version, find_prop, get_bool_prop,
    get_str_prop, prop_bool, prop_int, prop_str,
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

/// Engine A: strict float-free integer schema (`Eq`), raw JSON numeric coordinates,
/// rejects flip flags on collision cells, skips empty `properties` on wire.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct IntegerOnlyMap {
    #[serde(rename = "type", default = "default_map_type")]
    map_type: String,
    #[serde(default = "default_version")]
    version: String,
    #[serde(default = "default_tiledversion")]
    tiledversion: String,
    #[serde(default = "default_orientation")]
    orientation: String,
    #[serde(default = "default_renderorder")]
    renderorder: String,
    #[serde(default = "default_compressionlevel")]
    compressionlevel: i32,
    width: u32,
    height: u32,
    #[serde(default)]
    layers: Vec<IntegerLayer>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    properties: Vec<TiledProperty>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct IntegerLayer {
    name: String,
    width: Option<u32>,
    height: Option<u32>,
    encoding: Option<String>,
    compression: Option<String>,
    data: Option<TiledLayerData>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    properties: Vec<TiledProperty>,
}

/// Engine B: float-capable schema (`PartialEq` only), parallax/opacity floats,
/// supports H/V flip bits while rejecting diagonal flip, always serializes `properties`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
struct LayeredFloatMap {
    #[serde(rename = "type", default = "default_map_type")]
    map_type: String,
    #[serde(default = "default_version")]
    version: String,
    #[serde(default = "default_tiledversion")]
    tiledversion: String,
    #[serde(default = "default_orientation")]
    orientation: String,
    #[serde(default = "default_renderorder")]
    renderorder: String,
    #[serde(default = "default_compressionlevel")]
    compressionlevel: i32,
    width: u32,
    height: u32,
    #[serde(default)]
    parallaxoriginx: f64,
    #[serde(default)]
    layers: Vec<FloatLayer>,
    #[serde(default)]
    properties: Vec<TiledProperty>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
struct FloatLayer {
    name: String,
    opacity: f32,
    width: Option<u32>,
    height: Option<u32>,
    encoding: Option<String>,
    compression: Option<String>,
    data: Option<TiledLayerData>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    properties: Vec<TiledProperty>,
}

#[test]
fn integer_only_and_float_layered_engines_share_kit_tiled_with_independent_schemas() {
    // Consumer 1: float-free Eq map using CSV collision data and exact integer properties.
    let int_map = IntegerOnlyMap {
        map_type: default_map_type(),
        version: TILED_VERSION.to_owned(),
        tiledversion: TILED_EDITOR_VERSION.to_owned(),
        orientation: default_orientation(),
        renderorder: default_renderorder(),
        compressionlevel: default_compressionlevel(),
        width: 2,
        height: 2,
        layers: vec![IntegerLayer {
            name: "collision".to_owned(),
            width: Some(2),
            height: Some(2),
            encoding: Some("csv".to_owned()),
            compression: None,
            data: Some(TiledLayerData::Encoded("1, 2,\n9, 16".to_owned())),
            properties: vec![prop_str("role", "collision"), prop_int("plane", 1)],
        }],
        properties: vec![prop_int("map_id", 16), prop_bool("interior", false)],
    };
    let int_json = serde_json::to_string(&int_map).unwrap();
    let int_parsed: IntegerOnlyMap = serde_json::from_str(&int_json).unwrap();
    assert_eq!(int_parsed, int_map);

    let gids = decode_tilelayer_data(TileLayerRef {
        map_width: int_parsed.width,
        map_height: int_parsed.height,
        layer_width: int_parsed.layers[0].width,
        layer_height: int_parsed.layers[0].height,
        encoding: int_parsed.layers[0].encoding.as_deref(),
        compression: int_parsed.layers[0].compression.as_deref(),
        data: int_parsed.layers[0].data.as_ref(),
    })
    .unwrap();
    assert!(gids.iter().all(|&gid| gid & TILED_FLIP_ALL == 0));
    assert_eq!(&*gids, &[1, 2, 9, 16]);
    assert_eq!(
        get_str_prop(&int_parsed.layers[0].properties, "role"),
        Ok(Some("collision"))
    );
    assert_eq!(
        get_bool_prop(&int_parsed.properties, "interior"),
        Ok(Some(false))
    );
    assert_eq!(
        find_prop(&int_parsed.properties, "map_id")
            .unwrap()
            .and_then(|p| p.value.as_i64()),
        Some(16)
    );

    // Consumer 2: float-capable map with flip bits and omitted-type property JSON.
    let float_tmj = json!({
        "width": 2,
        "height": 1,
        "parallaxoriginx": 12.5,
        "layers": [{
            "name": "bg1",
            "opacity": 0.75,
            "width": 2,
            "height": 1,
            "data": [TILED_FLIP_H | 4, TILED_FLIP_V | 7],
            "properties": [
                { "name": "role", "value": "visual" },
                { "name": "tint", "type": "color", "value": "#ff112233" }
            ]
        }],
        "properties": []
    });
    let float_parsed: LayeredFloatMap = serde_json::from_value(float_tmj).unwrap();
    assert_eq!(float_parsed.version, TILED_VERSION);
    assert_eq!(float_parsed.tiledversion, TILED_EDITOR_VERSION);
    assert_eq!(float_parsed.orientation, "orthogonal");
    assert_eq!(float_parsed.renderorder, "right-down");
    assert_eq!(float_parsed.compressionlevel, -1);

    let bg_gids = decode_tilelayer_data(TileLayerRef {
        map_width: float_parsed.width,
        map_height: float_parsed.height,
        layer_width: float_parsed.layers[0].width,
        layer_height: float_parsed.layers[0].height,
        encoding: float_parsed.layers[0].encoding.as_deref(),
        compression: float_parsed.layers[0].compression.as_deref(),
        data: float_parsed.layers[0].data.as_ref(),
    })
    .unwrap();
    assert_eq!(bg_gids[0] & TILED_FLIP_H, TILED_FLIP_H);
    assert_eq!(bg_gids[0] & !TILED_FLIP_ALL, 4);
    assert_eq!(bg_gids[1] & TILED_FLIP_V, TILED_FLIP_V);
    assert_eq!(bg_gids[1] & TILED_FLIP_D, 0);
    assert_eq!(bg_gids[1] & !TILED_FLIP_ALL, 7);

    // Omitted `"type"` defaulted to `"string"`, and color property stays accessible via `find_prop`.
    assert_eq!(float_parsed.layers[0].properties[0].property_type, "string");
    assert_eq!(
        get_str_prop(&float_parsed.layers[0].properties, "role"),
        Ok(Some("visual"))
    );
    assert_eq!(
        find_prop(&float_parsed.layers[0].properties, "tint")
            .unwrap()
            .map(|p| (&p.property_type[..], p.value.as_str())),
        Some(("color", Some("#ff112233")))
    );

    // Duplicate properties and oversized short CSV fail closed for both consumers.
    let dup = vec![
        TiledProperty {
            name: "role".to_owned(),
            property_type: "string".to_owned(),
            value: Value::String("a".to_owned()),
        },
        prop_str("role", "b"),
    ];
    assert_eq!(get_str_prop(&dup, "role"), Err(PropertyError::Duplicate));

    let short = TiledLayerData::Encoded("1,2".to_owned());
    assert_eq!(
        decode_tilelayer_data(TileLayerRef {
            map_width: 4096,
            map_height: 4096,
            layer_width: Some(4096),
            layer_height: Some(4096),
            encoding: Some("csv"),
            compression: None,
            data: Some(&short),
        }),
        Err(TileLayerDataError::DataLengthMismatch {
            expected: 4096 * 4096,
            actual: 2,
        })
    );
}
