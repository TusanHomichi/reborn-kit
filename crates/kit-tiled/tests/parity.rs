//! Independent reference-policy parity tests for `kit-tiled`.
//!
//! Compares `decode_tilelayer_data` and property lookups against two
//! independent reference implementations representing:
//! - Policy A: pre-allocation CSV length check before token parsing.
//! - Policy B: legacy parse-before-length CSV decoding, documenting the sole
//!   ordering difference on inputs that are simultaneously wrong-length and
//!   contain an unparseable token.

use std::borrow::Cow;

use kit_tiled::{
    PropertyError, TileLayerDataError, TileLayerRef, TiledLayerData, TiledProperty,
    decode_tilelayer_data, find_prop, get_bool_prop, get_str_prop, prop_bool, prop_int, prop_str,
};

#[derive(Debug, Clone, PartialEq, Eq)]
enum RefErr {
    Encoding(String),
    Compression(String),
    Width(u32, u32),
    Height(u32, u32),
    Overflow,
    Missing(usize),
    Length(usize, usize),
    CsvToken(String),
}

fn ref_policy_a(layer: TileLayerRef<'_>) -> Result<Vec<u32>, RefErr> {
    if let Some(enc) = layer.encoding
        && enc != "csv"
    {
        return Err(RefErr::Encoding(enc.to_owned()));
    }
    if let Some(comp) = layer.compression
        && !comp.is_empty()
    {
        return Err(RefErr::Compression(comp.to_owned()));
    }
    if let Some(w) = layer.layer_width
        && w != layer.map_width
    {
        return Err(RefErr::Width(layer.map_width, w));
    }
    if let Some(h) = layer.layer_height
        && h != layer.map_height
    {
        return Err(RefErr::Height(layer.map_height, h));
    }
    let w = usize::try_from(layer.map_width).map_err(|_| RefErr::Overflow)?;
    let h = usize::try_from(layer.map_height).map_err(|_| RefErr::Overflow)?;
    let expected = w.checked_mul(h).ok_or(RefErr::Overflow)?;
    let payload = layer.data.ok_or(RefErr::Missing(expected))?;
    match payload {
        TiledLayerData::Array(arr) => {
            if arr.len() != expected {
                return Err(RefErr::Length(expected, arr.len()));
            }
            Ok(arr.clone())
        }
        TiledLayerData::Encoded(raw) => {
            let trimmed = raw.trim();
            let count = if trimmed.is_empty() {
                0
            } else {
                trimmed.bytes().filter(|&b| b == b',').count() + 1
            };
            if count != expected {
                return Err(RefErr::Length(expected, count));
            }
            let mut out = Vec::with_capacity(count);
            if !trimmed.is_empty() {
                for tok in trimmed.split(',') {
                    let t = tok.trim();
                    let g = t
                        .parse::<u32>()
                        .map_err(|_| RefErr::CsvToken(t.to_owned()))?;
                    out.push(g);
                }
            }
            Ok(out)
        }
    }
}

fn ref_policy_b_legacy(layer: TileLayerRef<'_>) -> Result<Vec<u32>, RefErr> {
    if let Some(enc) = layer.encoding
        && enc != "csv"
    {
        return Err(RefErr::Encoding(enc.to_owned()));
    }
    if let Some(comp) = layer.compression
        && !comp.is_empty()
    {
        return Err(RefErr::Compression(comp.to_owned()));
    }
    if let Some(w) = layer.layer_width
        && w != layer.map_width
    {
        return Err(RefErr::Width(layer.map_width, w));
    }
    if let Some(h) = layer.layer_height
        && h != layer.map_height
    {
        return Err(RefErr::Height(layer.map_height, h));
    }
    let expected = (layer.map_width as usize)
        .checked_mul(layer.map_height as usize)
        .ok_or(RefErr::Overflow)?;
    let payload = layer.data.ok_or(RefErr::Missing(expected))?;
    let gids: Cow<'_, [u32]> = match payload {
        TiledLayerData::Array(arr) => Cow::Borrowed(arr.as_slice()),
        TiledLayerData::Encoded(raw) => {
            let trimmed = raw.trim();
            if trimmed.is_empty() {
                Cow::Owned(Vec::new())
            } else {
                let mut out = Vec::new();
                for tok in trimmed.split(',') {
                    let t = tok.trim();
                    let g = t
                        .parse::<u32>()
                        .map_err(|_| RefErr::CsvToken(t.to_owned()))?;
                    out.push(g);
                }
                Cow::Owned(out)
            }
        }
    };
    if gids.len() != expected {
        return Err(RefErr::Length(expected, gids.len()));
    }
    Ok(gids.into_owned())
}

fn project_err(err: TileLayerDataError) -> RefErr {
    match err {
        TileLayerDataError::UnsupportedEncoding(e) => RefErr::Encoding(e),
        TileLayerDataError::UnsupportedCompression(c) => RefErr::Compression(c),
        TileLayerDataError::LayerWidthMismatch { expected, actual } => {
            RefErr::Width(expected, actual)
        }
        TileLayerDataError::LayerHeightMismatch { expected, actual } => {
            RefErr::Height(expected, actual)
        }
        TileLayerDataError::DimensionOverflow { .. } => RefErr::Overflow,
        TileLayerDataError::MissingData { expected } => RefErr::Missing(expected),
        TileLayerDataError::DataLengthMismatch { expected, actual } => {
            RefErr::Length(expected, actual)
        }
        TileLayerDataError::InvalidCsvGid { token } => RefErr::CsvToken(token),
        other => panic!("unexpected variant: {other:?}"),
    }
}

#[test]
fn decode_matches_policy_a_across_full_perturbation_matrix_and_pins_legacy_delta() {
    let payloads = [
        None,
        Some(TiledLayerData::Array(vec![])),
        Some(TiledLayerData::Array(vec![1, 2, 3, 4])),
        Some(TiledLayerData::Array(vec![1, 2])),
        Some(TiledLayerData::Encoded(String::new())),
        Some(TiledLayerData::Encoded("   \n\t ".to_owned())),
        Some(TiledLayerData::Encoded("1, 2,\n3, 4".to_owned())),
        Some(TiledLayerData::Encoded("1,2".to_owned())),
        Some(TiledLayerData::Encoded("1,bad,3,4".to_owned())),
        Some(TiledLayerData::Encoded("1,bad".to_owned())),
        Some(TiledLayerData::Encoded("1,2,3,".to_owned())),
        Some(TiledLayerData::Encoded("-1,2,3,4".to_owned())),
    ];
    let encodings = [None, Some("csv"), Some(""), Some("base64")];
    let compressions = [None, Some(""), Some("zlib")];
    let dims = [
        (0u32, 0u32, None, None),
        (2, 2, None, None),
        (2, 2, Some(2), Some(2)),
        (2, 2, Some(3), Some(2)),
        (2, 2, Some(2), Some(3)),
        (2, 2, Some(3), Some(4)),
    ];

    let mut legacy_delta_count = 0usize;

    for &(map_width, map_height, layer_width, layer_height) in &dims {
        for &encoding in &encodings {
            for &compression in &compressions {
                for payload in &payloads {
                    let input = TileLayerRef {
                        map_width,
                        map_height,
                        layer_width,
                        layer_height,
                        encoding,
                        compression,
                        data: payload.as_ref(),
                    };
                    let kit = decode_tilelayer_data(input)
                        .map(Cow::into_owned)
                        .map_err(project_err);
                    let a = ref_policy_a(input);
                    let b = ref_policy_b_legacy(input);

                    assert_eq!(kit, a, "exact policy A parity failed on {input:?}");

                    if kit != b {
                        // The sole documented difference: doubly-broken CSV that is both wrong
                        // length and contains an unparseable token.
                        assert!(matches!(kit, Err(RefErr::Length(_, _))));
                        assert!(matches!(b, Err(RefErr::CsvToken(_))));
                        legacy_delta_count += 1;
                    }
                }
            }
        }
    }

    assert!(
        legacy_delta_count > 0,
        "perturbation matrix must exercise the doubly-broken CSV delta"
    );
}

#[test]
fn property_lookup_matches_independent_linear_scan_oracle() {
    fn oracle_find<'a>(
        props: &'a [TiledProperty],
        name: &str,
    ) -> Result<Option<&'a TiledProperty>, PropertyError> {
        let found: Vec<&TiledProperty> = props.iter().filter(|p| p.name == name).collect();
        match found.len() {
            0 => Ok(None),
            1 => Ok(Some(found[0])),
            _ => Err(PropertyError::Duplicate),
        }
    }

    let sets: Vec<Vec<TiledProperty>> = vec![
        vec![],
        vec![
            prop_str("a", "hello"),
            prop_bool("b", true),
            prop_int("c", 9),
        ],
        vec![prop_int("a", 1), prop_str("a", "two")],
        vec![
            prop_bool("flag", false),
            prop_int("other", 0),
            prop_bool("flag", true),
        ],
    ];

    for props in &sets {
        for key in ["a", "b", "c", "flag", "other", "missing"] {
            assert_eq!(find_prop(props, key), oracle_find(props, key));

            let expected_str = oracle_find(props, key).and_then(|opt| match opt {
                None => Ok(None),
                Some(p) => p
                    .value
                    .as_str()
                    .map(Some)
                    .ok_or(PropertyError::WrongType { expected: "string" }),
            });
            assert_eq!(get_str_prop(props, key), expected_str);

            let expected_bool = oracle_find(props, key).and_then(|opt| match opt {
                None => Ok(None),
                Some(p) => p
                    .value
                    .as_bool()
                    .map(Some)
                    .ok_or(PropertyError::WrongType { expected: "bool" }),
            });
            assert_eq!(get_bool_prop(props, key), expected_bool);
        }
    }
}
