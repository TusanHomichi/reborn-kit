//! Isolated allocation-bound regression test for compact eager file families.
//!
//! Runs in its own single-test integration binary so global allocator stats
//! reflect only the measured calls. Synthesizes a multi-map pack shaped like
//! dense tile-layer maps (`Ty::Any` arrays of 5-field tile cell objects and
//! collision arrays, pretty-printed) with positive bounds and negative controls.

use allocation_counter::measure;
use kit_diag::SourceMap;
use kit_pack::compose::DocWire;
use kit_pack::content::ContentSpec;
use kit_pack::discovery::open_pack;
use kit_pack::key::KeyTy;
use kit_pack::loader::{LoadOptions, load, load_checked};
use kit_pack::manifest::GameExt;
use kit_pack::num::FloatPolicy;
use kit_pack::source::MemorySource;
use kit_pack::ty::{
    DocSpec, Encoding, Extras, FieldDef, Layout, Order, PackSpec, Rows, StructTy, TableSpec, Ty,
};
use serde::Deserialize;
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::Instant;

#[derive(Debug, Deserialize, PartialEq)]
struct SynthTile {
    tile: u16,
    palette: u8,
    flip_x: bool,
    flip_y: bool,
    high_priority: bool,
}

#[derive(Debug, Deserialize, PartialEq)]
struct SynthLayer {
    name: String,
    width: u16,
    height: u16,
    tiles: Vec<SynthTile>,
}

#[derive(Debug, Deserialize, PartialEq)]
struct SynthMap {
    id: String,
    width: u16,
    height: u16,
    tile_size: u16,
    chest: Option<u16>,
    layers: Vec<SynthLayer>,
    collision: Vec<u8>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct EmptyExt {}

impl GameExt for EmptyExt {
    const NAMESPACE: &'static str = "synth";
}

fn manifest(id: &str, kind: &str) -> Vec<u8> {
    serde_json::to_vec(&json!({
        "schema_version": 1,
        "id": id,
        "name": id,
        "version": "1.0.0",
        "kind": kind
    }))
    .expect("manifest")
}

fn map_spec(compact: bool) -> ContentSpec {
    let items = TableSpec {
        name: Some("items".into()),
        key: KeyTy::int(3),
        encoding: Encoding::KeyedArray {
            key_fields: vec!["id".into()],
            order: Order::Stable,
        },
        rows: Rows::Uniform(Ty::Struct(StructTy::of(vec![(
            "name",
            FieldDef::req(Ty::Str {
                max_chars: 32,
                charset: None,
            }),
        )]))),
        add: true,
        delete: true,
        min_rows: 0,
        max_rows: None,
    };
    let layer = Ty::Struct(StructTy::of(vec![
        (
            "name",
            FieldDef::req(Ty::Str {
                max_chars: 32,
                charset: None,
            }),
        ),
        ("width", FieldDef::req(Ty::Int { min: 1, max: 256 })),
        ("height", FieldDef::req(Ty::Int { min: 1, max: 256 })),
        ("tiles", FieldDef::req(Ty::Any)),
    ]));
    let map = Ty::Struct(StructTy::of(vec![
        (
            "id",
            FieldDef::req(Ty::Str {
                max_chars: 32,
                charset: None,
            }),
        ),
        ("width", FieldDef::req(Ty::Int { min: 1, max: 256 })),
        ("height", FieldDef::req(Ty::Int { min: 1, max: 256 })),
        ("tile_size", FieldDef::req(Ty::Int { min: 8, max: 64 })),
        (
            "chest",
            FieldDef::opt(Ty::Ref {
                table: "items".into(),
                key: KeyTy::int(3),
            }),
        ),
        (
            "layers",
            FieldDef::req(Ty::List {
                item: Box::new(layer),
                max_items: 8,
            }),
        ),
        ("collision", FieldDef::req(Ty::Any)),
    ]));
    let doc = |root| DocSpec {
        root,
        floats: FloatPolicy::Disallow,
        layout: Layout::File,
        extras: Extras::Refuse,
    };
    let pack = PackSpec {
        docs: BTreeMap::from([
            ("items".into(), doc(Ty::Table(Box::new(items)))),
            ("maps".into(), doc(map)),
        ]),
        budgets: Vec::new(),
    };
    let b = ContentSpec::builder(pack)
        .file("items", "data/items.json")
        .each_file("maps", "maps", "json")
        .open_family("maps");
    if compact { b.compact("maps") } else { b }
        .build()
        .expect("spec")
}

/// Builds a synthetic dense map JSON document with `layers` × `width * height`
/// pretty-printed 5-field tile cell objects and a collision array.
fn synth_map_json(index: usize, width: usize, height: usize) -> String {
    let cells: Vec<Value> = (0..(width * height))
        .map(|i| {
            json!({
                "tile": (index * 31 + i) % 1024,
                "palette": i % 8,
                "flip_x": (i & 1) != 0,
                "flip_y": (i & 2) != 0,
                "high_priority": (i & 4) != 0,
            })
        })
        .collect();
    let collision: Vec<u8> = (0..(width * height)).map(|i| (i % 4) as u8).collect();
    let doc = json!({
        "id": format!("map_{index:03}"),
        "width": width,
        "height": height,
        "tile_size": 16,
        "chest": 1,
        "layers": [
            {"name": "bg", "width": width, "height": height, "tiles": cells},
            {"name": "fg", "width": width, "height": height, "tiles": cells}
        ],
        "collision": collision,
    });
    serde_json::to_string_pretty(&doc).expect("pretty json")
}

fn retained_bytes_of<T>(value: T) -> u64 {
    let info = measure(|| drop(value));
    u64::try_from(-info.bytes_current).unwrap_or(0)
}

#[test]
fn compact_eager_family_memory_bounds_and_negative_controls() {
    const MAP_COUNT: usize = 20;
    const WIDTH: usize = 32;
    const HEIGHT: usize = 32;

    let mut root_src = MemorySource::new("root")
        .with("mod.json", manifest("base", "base"))
        .with("data/items.json", r#"[{"id": 1, "name": "Key"}]"#);
    let mut map_names = Vec::with_capacity(MAP_COUNT);
    let mut total_pretty_bytes: u64 = 0;
    for i in 0..MAP_COUNT {
        let path = format!("maps/map_{i:03}.json");
        let text = synth_map_json(i, WIDTH, HEIGHT);
        total_pretty_bytes += text.len() as u64;
        root_src.insert(&path, text);
        map_names.push(path);
    }
    let root_arc = Arc::new(root_src);

    // --- 1. Negative control: non-compact eager family retains full base + composed DOMs ---
    let mut s_plain = SourceMap::new();
    let p_plain = open_pack::<EmptyExt>(root_arc.clone(), &mut s_plain).expect("open");
    let plain_spec = map_spec(false);
    let mut plain_content = None;
    let plain_load_info = measure(|| {
        plain_content = Some(
            load(
                &plain_spec,
                &[&p_plain],
                &LoadOptions::default(),
                &mut s_plain,
            )
            .expect("plain loads"),
        );
    });
    let plain_content = plain_content.expect("loaded");
    let plain_retained = retained_bytes_of(plain_content);
    drop(s_plain);

    assert!(
        plain_retained > total_pretty_bytes * 5,
        "negative control: non-compact Content should retain >5x pretty JSON \
         (got {plain_retained} B vs {total_pretty_bytes} B pretty JSON)"
    );

    // --- 2. Compact unpatched eager family: tiny retained Content & bounded load peak ---
    let mut s_compact = SourceMap::new();
    let p_compact = open_pack::<EmptyExt>(root_arc.clone(), &mut s_compact).expect("open");
    let compact_spec = map_spec(true);
    let mut compact_content = None;
    let compact_load_info = measure(|| {
        compact_content = Some(
            load(
                &compact_spec,
                &[&p_compact],
                &LoadOptions::default(),
                &mut s_compact,
            )
            .expect("compact loads"),
        );
    });
    let compact_content = compact_content.expect("loaded");

    assert!(
        compact_load_info.bytes_max < plain_load_info.bytes_max / 3,
        "compact load peak ({} B) must be < 1/3 of non-compact peak ({} B)",
        compact_load_info.bytes_max,
        plain_load_info.bytes_max
    );

    // --- 3. Ephemeral `.decode_as()` vs `.value() + from_value()` across all maps ---
    let t_decode = Instant::now();
    let decode_as_info = measure(|| {
        for (i, name) in map_names.iter().enumerate() {
            let map: SynthMap = compact_content
                .decode_as(name)
                .unwrap_or_else(|e| panic!("decode_as {name}: {e}"));
            assert_eq!(map.id, format!("map_{i:03}"));
            assert_eq!(map.layers.len(), 2);
            assert_eq!(map.layers[0].tiles.len(), WIDTH * HEIGHT);
            assert_eq!(map.collision.len(), WIDTH * HEIGHT);
            drop(map);
        }
    });
    let decode_as_ms = t_decode.elapsed().as_secs_f64() * 1000.0;
    assert_eq!(
        decode_as_info.bytes_current, 0,
        "ephemeral .decode_as() across all maps must retain 0 bytes in Content"
    );
    assert!(
        decode_as_info.bytes_max < plain_retained / 6,
        "ephemeral .decode_as() peak ({} B) must stay O(1 map), far below full DOM ({} B)",
        decode_as_info.bytes_max,
        plain_retained
    );

    // Negative control: `.value() + serde_json::from_value` allocates the intermediate Value DOM.
    let t_val = Instant::now();
    let value_loop_info = measure(|| {
        for (i, name) in map_names.iter().enumerate() {
            let Some(DocWire::File(v)) = compact_content.value(name) else {
                panic!("missing {name}");
            };
            let map: SynthMap = serde_json::from_value(v).expect("from_value");
            assert_eq!(map.id, format!("map_{i:03}"));
            drop(map);
        }
    });
    let value_loop_ms = t_val.elapsed().as_secs_f64() * 1000.0;
    assert_eq!(
        value_loop_info.bytes_current, 0,
        "ephemeral .value() across all maps must retain 0 bytes in Content"
    );
    assert!(
        value_loop_info.bytes_max < plain_retained / 4,
        "ephemeral .value() peak ({} B) must stay O(1 map), far below full DOM ({} B)",
        value_loop_info.bytes_max,
        plain_retained
    );
    assert!(
        decode_as_info.bytes_total * 4 < value_loop_info.bytes_total,
        ".decode_as() total bytes ({} B) must be >4x smaller than .value()+from_value ({} B)",
        decode_as_info.bytes_total,
        value_loop_info.bytes_total
    );
    assert!(
        decode_as_info.count_total * 10 < value_loop_info.count_total,
        ".decode_as() alloc count ({}) must be >10x smaller than .value()+from_value ({})",
        decode_as_info.count_total,
        value_loop_info.count_total
    );

    // Check retained bytes of compact Content BEFORE any `.get()`.
    let compact_retained = retained_bytes_of(compact_content);
    drop(s_compact);
    assert!(
        compact_retained < total_pretty_bytes,
        "compact Content ({compact_retained} B) must stay below raw pretty JSON ({total_pretty_bytes} B)"
    );
    assert!(
        compact_retained < plain_retained / 6,
        "compact Content ({compact_retained} B) must be >6x smaller than non-compact ({plain_retained} B)"
    );

    // --- 4. Lazy OnceLock on `.get()` caches only requested doc, zero allocs on repeat ---
    let mut s_get = SourceMap::new();
    let p_get = open_pack::<EmptyExt>(root_arc.clone(), &mut s_get).expect("open");
    let content = load_checked(
        &compact_spec,
        &[&p_get],
        &LoadOptions::default(),
        &mut s_get,
    )
    .expect("load_checked");
    assert!(s_get.parse_counts().values().all(|&n| n == 1));

    let mut first_ptr: *const _ = std::ptr::null();
    let first_get = measure(|| {
        let node = content.get(&map_names[0]).expect("first get");
        first_ptr = std::ptr::from_ref(node);
    });
    assert!(
        first_get.bytes_current > 0,
        "first .get() materializes OnceLock"
    );

    let second_get = measure(|| {
        let node = content.get(&map_names[0]).expect("second get");
        assert_eq!(std::ptr::from_ref(node), first_ptr);
    });
    assert_eq!(second_get.count_total, 0, "repeat .get() must not allocate");
    assert_eq!(second_get.bytes_total, 0, "repeat .get() must not allocate");

    let one_cached_retained = retained_bytes_of(content);
    assert!(
        one_cached_retained < plain_retained / 3,
        "caching 1 of {MAP_COUNT} maps ({one_cached_retained} B) must stay far below non-compact ({plain_retained} B)"
    );

    // --- 5. Patching 1 of N maps retains only that 1 patched Node + compact bases ---
    let overlay_src = Arc::new(
        MemorySource::new("mod1")
            .with("mod.json", manifest("mod1", "overlay"))
            .with("patches/maps/map_000.json", r#"{"tile_size": 32}"#),
    );
    let mut s_patched = SourceMap::new();
    let p_root = open_pack::<EmptyExt>(root_arc, &mut s_patched).expect("root");
    let p_mod = open_pack::<EmptyExt>(overlay_src, &mut s_patched).expect("mod");
    let patched_content = load(
        &compact_spec,
        &[&p_root, &p_mod],
        &LoadOptions::default(),
        &mut s_patched,
    )
    .expect("patched loads");
    let patched_decode_as = measure(|| {
        let map: SynthMap = patched_content
            .decode_as(&map_names[0])
            .expect("patched decode_as");
        assert_eq!(map.tile_size, 32);
        drop(map);
    });
    let patched_value_decode = measure(|| {
        let Some(DocWire::File(v0)) = patched_content.value(&map_names[0]) else {
            panic!("patched map_000");
        };
        let map: SynthMap = serde_json::from_value(v0).expect("patched from_value");
        assert_eq!(map.tile_size, 32);
        drop(map);
    });
    assert!(
        patched_decode_as.bytes_total * 4 < patched_value_decode.bytes_total,
        "patched member .decode_as() ({} B) must be >4x smaller than .value()+from_value ({} B)",
        patched_decode_as.bytes_total,
        patched_value_decode.bytes_total
    );
    let patched_retained = retained_bytes_of(patched_content);
    println!(
        "maps={MAP_COUNT} ({WIDTH}x{HEIGHT}x2 layers): pretty={total_pretty_bytes} B, \
         plain_retained={plain_retained} B, compact_retained={compact_retained} B, \
         plain_peak={} B, compact_peak={} B, \
         decode_as_total={} B ({} allocs, {decode_as_ms:.1} ms, peak={} B), \
         value_loop_total={} B ({} allocs, {value_loop_ms:.1} ms, peak={} B), \
         patched_decode_as={} B vs patched_value={} B, \
         one_cached_retained={one_cached_retained} B, patched_retained={patched_retained} B",
        plain_load_info.bytes_max,
        compact_load_info.bytes_max,
        decode_as_info.bytes_total,
        decode_as_info.count_total,
        decode_as_info.bytes_max,
        value_loop_info.bytes_total,
        value_loop_info.count_total,
        value_loop_info.bytes_max,
        patched_decode_as.bytes_total,
        patched_value_decode.bytes_total,
    );
    assert!(
        patched_retained < plain_retained / 3,
        "1 patched compact map ({patched_retained} B) must stay far below non-compact ({plain_retained} B)"
    );
}
