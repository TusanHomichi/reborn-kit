//! Allocation-bound proofs for `kit-tiled`.
//!
//! Runs in its own integration test binary so allocation counts reflect only
//! the measured call.

use allocation_counter::measure;
use kit_tiled::{
    TileLayerDataError, TileLayerRef, TiledLayerData, decode_tilelayer_data, find_prop,
    get_bool_prop, get_str_prop, prop_bool, prop_str,
};

#[test]
fn array_decode_and_short_csv_oversized_dims_and_property_lookups_stay_bounded() {
    let array_payload = TiledLayerData::Array(vec![1, 2, 3, 4, 5, 6, 7, 8, 9]);
    let arr_info = measure(|| {
        let gids = decode_tilelayer_data(TileLayerRef {
            map_width: 3,
            map_height: 3,
            layer_width: Some(3),
            layer_height: Some(3),
            encoding: None,
            compression: None,
            data: Some(&array_payload),
        })
        .unwrap();
        assert_eq!(gids.len(), 9);
    });
    assert_eq!(arr_info.count_total, 0, "Array decode must be zero-copy");
    assert_eq!(arr_info.bytes_total, 0);

    // Oversized dimensions with short CSV must reject without allocating for expected size.
    let short_csv = TiledLayerData::Encoded("1,2,3".to_owned());
    let oom_guard_info = measure(|| {
        let err = decode_tilelayer_data(TileLayerRef {
            map_width: 65535,
            map_height: 65535,
            layer_width: Some(65535),
            layer_height: Some(65535),
            encoding: Some("csv"),
            compression: None,
            data: Some(&short_csv),
        })
        .unwrap_err();
        assert_eq!(
            err,
            TileLayerDataError::DataLengthMismatch {
                expected: 65535_usize * 65535_usize,
                actual: 3,
            }
        );
    });
    assert_eq!(
        oom_guard_info.count_total, 0,
        "oversized-dim short CSV rejection must not allocate"
    );

    // Valid CSV allocates exactly one Vec<u32> sized to token_count with no growth reallocations.
    let valid_csv = TiledLayerData::Encoded(
        (1..=64u32)
            .map(|v| v.to_string())
            .collect::<Vec<_>>()
            .join(","),
    );
    let csv_info = measure(|| {
        let gids = decode_tilelayer_data(TileLayerRef {
            map_width: 8,
            map_height: 8,
            layer_width: Some(8),
            layer_height: Some(8),
            encoding: Some("csv"),
            compression: None,
            data: Some(&valid_csv),
        })
        .unwrap();
        assert_eq!(gids.len(), 64);
    });
    assert_eq!(
        csv_info.count_total, 1,
        "valid CSV decode should perform one exact-capacity allocation"
    );
    assert_eq!(
        csv_info.bytes_total,
        (64 * std::mem::size_of::<u32>()) as u64
    );

    // Unique property lookups allocate nothing.
    let props = vec![prop_str("role", "collision"), prop_bool("solid", true)];
    let lookup_info = measure(|| {
        assert!(find_prop(&props, "role").unwrap().is_some());
        assert_eq!(get_str_prop(&props, "role").unwrap(), Some("collision"));
        assert_eq!(get_bool_prop(&props, "solid").unwrap(), Some(true));
        assert_eq!(get_str_prop(&props, "absent").unwrap(), None);
    });
    assert_eq!(lookup_info.count_total, 0);
    assert_eq!(lookup_info.bytes_total, 0);
}
