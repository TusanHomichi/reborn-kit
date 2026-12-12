//! Codec-aware document diffing (`ContentSpec::diff_doc`), added open-family
//! document encoding (`ContentSpec::added_doc`), and shorthand-aware
//! shareability audits (`audit_shareability` / `ensure_shareable`).

mod quests;
mod support;

use kit_diag::SourceMap;
use kit_pack::codec::{CodecCx, CodecError, ShorthandCodec};
use kit_pack::compose::{DocWire, decode_doc};
use kit_pack::content::{ContentSpec, Site};
use kit_pack::error::PatchErrorKind;
use kit_pack::key::KeyTy;
use kit_pack::loader::{LoadOptions, load};
use kit_pack::node::Node;
use kit_pack::num::FloatPolicy;
use kit_pack::report::{KitPackError, KitPackErrorKind};
use kit_pack::share::{Derived, ShareError, ShareNotice, audit_shareability, ensure_shareable};
use kit_pack::source::{MemorySource, RelPath};
use kit_pack::ty::{
    DocSpec, Encoding, Extras, FieldDef, Layout, Order, PackSpec, Rows, StructTy, TableSpec, Ty,
};
use serde_json::{Map, Value, json};
use std::collections::{BTreeMap, BTreeSet};
use support::{manifest, open, overlay};

fn str_ty(max_chars: u32) -> Ty {
    Ty::Str {
        max_chars,
        charset: None,
    }
}

fn text_list() -> FieldDef {
    FieldDef::req(Ty::List {
        item: Box::new(str_ty(40)),
        max_items: 4,
    })
}

fn map_table(row: Ty) -> Ty {
    Ty::Table(Box::new(TableSpec {
        name: None,
        key: KeyTy::str(16),
        encoding: Encoding::MapObject,
        rows: Rows::Uniform(row),
        add: true,
        delete: true,
        min_rows: 0,
        max_rows: None,
    }))
}

fn entry_struct() -> StructTy {
    StructTy::of(vec![
        ("speaker", FieldDef::req(str_ty(16))),
        ("text", text_list()),
        ("face", FieldDef::opt(Ty::Int { min: 0, max: 9 })),
    ])
}

/// Encodes and expands `mood: "calm" | "glad" | "grim"` <-> `face: 0 | 1 | 2`.
struct MoodCodec;

impl ShorthandCodec for MoodCodec {
    fn name(&self) -> &'static str {
        "mood"
    }
    fn keys(&self) -> &'static [&'static str] {
        &["mood"]
    }
    fn writes(&self) -> &'static [&'static str] {
        &["face"]
    }
    fn expand(
        &self,
        _: &CodecCx<'_>,
        base: &Value,
        shorthand: &Map<String, Value>,
    ) -> Result<Value, CodecError> {
        let face = match shorthand.get("mood").and_then(Value::as_str) {
            Some("calm") => 0,
            Some("glad") => 1,
            Some("grim") => 2,
            _ => return Err("unknown mood".into()),
        };
        let mut out = base.clone();
        out["face"] = json!(face);
        Ok(out)
    }
    fn encode(&self, _: &CodecCx<'_>, _base: &Value, edited: &Value) -> Option<Map<String, Value>> {
        let mood = match edited.get("face").and_then(Value::as_i64) {
            Some(0) => "calm",
            Some(1) => "glad",
            Some(2) => "grim",
            _ => return None,
        };
        Some(Map::from_iter([("mood".to_owned(), json!(mood))]))
    }
}

/// Only encodes `"!"`-prefixed lines cleanly into `bang: ...` and writes `text`
/// (same `writes()` as [`quests::Say`] to exercise overlap resolution).
struct BangFirstCodec;

impl ShorthandCodec for BangFirstCodec {
    fn name(&self) -> &'static str {
        "bang"
    }
    fn keys(&self) -> &'static [&'static str] {
        &["bang"]
    }
    fn writes(&self) -> &'static [&'static str] {
        &["text"]
    }
    fn expand(
        &self,
        _: &CodecCx<'_>,
        base: &Value,
        shorthand: &Map<String, Value>,
    ) -> Result<Value, CodecError> {
        let s = shorthand
            .get("bang")
            .and_then(Value::as_str)
            .ok_or("not string")?;
        let mut out = base.clone();
        out["text"] = json!([format!("!{s}")]);
        Ok(out)
    }
    fn encode(&self, _: &CodecCx<'_>, _base: &Value, edited: &Value) -> Option<Map<String, Value>> {
        let [line] = edited["text"].as_array()?.as_slice() else {
            return None;
        };
        let rest = line.as_str()?.strip_prefix('!')?;
        Some(Map::from_iter([("bang".to_owned(), json!(rest))]))
    }
}

/// Map-root codec verifying `CodecCx::doc` (the family member path),
/// `CodecCx::layer` (from `assets`), and untouched `KeepFromRoot` extras.
struct RouteRootCodec;

impl ShorthandCodec for RouteRootCodec {
    fn name(&self) -> &'static str {
        "route"
    }
    fn keys(&self) -> &'static [&'static str] {
        &["route"]
    }
    fn writes(&self) -> &'static [&'static str] {
        &["art"]
    }
    fn expand(
        &self,
        cx: &CodecCx<'_>,
        base: &Value,
        shorthand: &Map<String, Value>,
    ) -> Result<Value, CodecError> {
        let mode = shorthand
            .get("route")
            .and_then(Value::as_str)
            .ok_or("bad route")?;
        let path = format!("maps/{}.png", mode);
        let rel = RelPath::parse(&path).map_err(|_| "bad rel")?;
        if cx.assets.get(&rel).copied() != Some(cx.layer) || cx.doc != "maps/town.json" {
            return Err("unexpected cx".into());
        }
        let mut out = base.clone();
        out["art"] = json!(path);
        Ok(out)
    }
    fn encode(
        &self,
        cx: &CodecCx<'_>,
        _base: &Value,
        edited: &Value,
    ) -> Option<Map<String, Value>> {
        if cx.doc != "maps/town.json" {
            return None;
        }
        let art = edited.get("art")?.as_str()?;
        let mode = art.strip_prefix("maps/")?.strip_suffix(".png")?;
        let rel = RelPath::parse(art).ok()?;
        (cx.assets.get(&rel).copied() == Some(cx.layer))
            .then(|| Map::from_iter([("route".to_owned(), json!(mode))]))
    }
}

#[derive(Clone, Copy)]
enum BugMode {
    EmptyMap,
    OutsideKey,
    BadExpand,
}

struct BuggyCodec(BugMode);

impl ShorthandCodec for BuggyCodec {
    fn name(&self) -> &'static str {
        "buggy"
    }
    fn keys(&self) -> &'static [&'static str] {
        &["bug"]
    }
    fn writes(&self) -> &'static [&'static str] {
        &["text"]
    }
    fn expand(
        &self,
        _: &CodecCx<'_>,
        base: &Value,
        shorthand: &Map<String, Value>,
    ) -> Result<Value, CodecError> {
        let mut out = base.clone();
        out["text"] = match self.0 {
            BugMode::BadExpand => json!(["corrupt"]),
            _ => json!([shorthand.get("bug").and_then(Value::as_str).unwrap_or("")]),
        };
        Ok(out)
    }
    fn encode(
        &self,
        _: &CodecCx<'_>,
        _base: &Value,
        _edited: &Value,
    ) -> Option<Map<String, Value>> {
        match self.0 {
            BugMode::EmptyMap => Some(Map::new()),
            BugMode::OutsideKey => Some(Map::from_iter([("alien".to_owned(), json!("x"))])),
            BugMode::BadExpand => Some(Map::from_iter([("bug".to_owned(), json!("ok"))])),
        }
    }
}

fn load_patch_round_trip(
    spec: &ContentSpec,
    root: MemorySource,
    patch_files: &[(&str, Value)],
    extra_assets: &[(&str, &[u8])],
    caps: &[&str],
    doc_name: &str,
) -> Value {
    let mut sources = SourceMap::new();
    let base_pack = open(root, &mut sources);
    let mut ov = MemorySource::new("export").with(
        "mod.json",
        manifest("export", "overlay", json!({"capabilities": caps})),
    );
    for (p, v) in patch_files {
        ov = ov.with(p, v.to_string());
    }
    for (p, b) in extra_assets {
        ov = ov.with(p, b.to_vec());
    }
    let overlay_pack = open(ov, &mut sources);
    let mut content = load(
        spec,
        &[&base_pack, &overlay_pack],
        &LoadOptions::default(),
        &mut sources,
    )
    .expect("exported overlay loads");
    let node = content
        .doc(doc_name, &mut sources)
        .expect("document composes")
        .clone();
    let spec_key = if spec.pack().docs.contains_key(doc_name) {
        doc_name
    } else {
        spec.owner(&RelPath::parse(doc_name).expect("valid doc path"))
            .expect("owned doc path")
            .spec
    };
    let doc_spec = &spec.pack().docs[spec_key];
    kit_pack::compose::encode_doc(doc_spec, &node).into_file_or_first()
}

trait WireExt {
    fn into_file_or_first(self) -> Value;
}

impl WireExt for DocWire {
    fn into_file_or_first(self) -> Value {
        match self {
            DocWire::File(v) => v,
            DocWire::Dir(mut files) => files.pop_first().map_or(Value::Null, |(_, v)| v),
        }
    }
}

fn assert_patch_round_trips(
    spec: &ContentSpec,
    base_root: MemorySource,
    root_doc_path: &str,
    spec_or_member: &str,
    base_json: Value,
    edited_json: Value,
    assets: &BTreeMap<RelPath, usize>,
) -> DocWire {
    let spec_key = RelPath::parse(spec_or_member)
        .ok()
        .and_then(|p| spec.owner(&p))
        .map_or(spec_or_member, |o| o.spec);
    let doc_spec = &spec.pack().docs[spec_key];
    let base = decode_doc(doc_spec, &DocWire::File(base_json.clone())).expect("base");
    let edited = decode_doc(doc_spec, &DocWire::File(edited_json.clone())).expect("edited");
    let wire = spec
        .diff_doc(spec_or_member, &base, &edited, &BTreeSet::new(), 1, assets)
        .expect("diff succeeds")
        .expect("non-empty diff");

    let mut sources = SourceMap::new();
    let root = open(
        base_root.with(root_doc_path, base_json.to_string()),
        &mut sources,
    );
    let mut ov =
        MemorySource::new("export").with("mod.json", manifest("export", "overlay", json!({})));
    match &wire {
        DocWire::File(v) => {
            let patch_path = format!("patches/{root_doc_path}");
            ov = ov.with(&patch_path, v.to_string());
        }
        DocWire::Dir(_) => panic!("use dir helper for merged dir"),
    }
    for (rel, &layer) in assets {
        if layer > 0 {
            ov = ov.with(&format!("assets/{rel}"), "asset");
        }
    }
    let ov_pack = open(ov, &mut sources);
    let mut content = load(
        spec,
        &[&root, &ov_pack],
        &LoadOptions::default(),
        &mut sources,
    )
    .expect("patch loads");
    let doc_id = if spec_or_member == root_doc_path {
        spec.owner(&RelPath::parse(root_doc_path).unwrap())
            .map_or(spec_or_member.to_owned(), |o| o.doc)
    } else {
        spec_or_member.to_owned()
    };
    let loaded = content.doc(&doc_id, &mut sources).expect("doc").clone();
    assert_eq!(loaded, edited, "round-trip mismatch for {spec_or_member}");
    wire
}

#[test]
fn diff_doc_round_trips_across_sites_mixed_edits_and_merged_dirs() {
    let quests_spec = quests::content_spec();
    let base_quests = json!({
        "title": "Main",
        "trees": [
            {
                "id": 1,
                "label": "intro",
                "entries": {"greet": {"speaker": "guard", "text": ["Halt."], "face": 0}},
                "steps": [{"id": 1, "cue": "start", "text": ["Go."]}]
            }
        ]
    });
    let mut edited_quests = base_quests.clone();
    // Mixed plain (`speaker`) + shorthand (`text`) on one nested record.
    edited_quests["trees"][0]["entries"]["greet"]["speaker"] = json!("captain");
    edited_quests["trees"][0]["entries"]["greet"]["text"] = json!(["Move", "along."]);
    // Step shorthand edit.
    edited_quests["trees"][0]["steps"][0]["text"] = json!(["Wait."]);

    let wire = assert_patch_round_trips(
        &quests_spec,
        quests::root_source(),
        "data/quests.json",
        "quests",
        base_quests.clone(),
        edited_quests.clone(),
        &BTreeMap::new(),
    );
    let DocWire::File(patch_val) = wire else {
        panic!("file");
    };
    assert_eq!(
        patch_val["trees"]["1"]["entries"]["greet"],
        json!({"speaker": "captain", "say": "Move|along."})
    );
    assert_eq!(
        patch_val["trees"]["1"]["steps"]["1"],
        json!({"say": "Wait."})
    );

    // Calling diff_doc with single-file placement path (`data/quests.json`) also resolves & round-trips.
    let wire_by_path = assert_patch_round_trips(
        &quests_spec,
        quests::root_source(),
        "data/quests.json",
        "data/quests.json",
        base_quests,
        edited_quests,
        &BTreeMap::new(),
    );
    assert_eq!(wire_by_path, DocWire::File(patch_val));

    // Merged directory: scenes/*/cues -> DocWire::Dir with shorthand + strict round-trip.
    let scenes_spec = &quests_spec.pack().docs["scenes"];
    let base_scenes = decode_doc(
        scenes_spec,
        &DocWire::Dir(BTreeMap::from([
            (
                "one.json".into(),
                json!({"dawn": {"cues": {"a": {"speaker": "bird", "text": ["Tweet."]}}}}),
            ),
            (
                "two.json".into(),
                json!({"dusk": {"cues": {"b": {"speaker": "owl", "text": ["Hoot."]}}}}),
            ),
        ])),
    )
    .expect("base scenes");
    let edited_scenes = decode_doc(
        scenes_spec,
        &DocWire::Dir(BTreeMap::from([
            (
                "one.json".into(),
                json!({"dawn": {"cues": {"a": {"speaker": "bird", "text": ["Chirp!", "Loud."]}}}}),
            ),
            (
                "two.json".into(),
                json!({"dusk": {"cues": {"b": {"speaker": "owl", "text": ["Hoot."]}}}}),
            ),
        ])),
    )
    .expect("edited scenes");
    let dir_wire = quests_spec
        .diff_doc(
            "scenes",
            &base_scenes,
            &edited_scenes,
            &BTreeSet::new(),
            1,
            &BTreeMap::new(),
        )
        .expect("dir diff")
        .expect("dir non-empty");
    let DocWire::Dir(ref dir_files) = dir_wire else {
        panic!("expected Dir wire");
    };
    assert_eq!(dir_files.len(), 1);
    assert_eq!(
        dir_files["one.json"],
        json!({"dawn": {"cues": {"a": {"say": "Chirp!|Loud."}}}})
    );

    let mut sources = SourceMap::new();
    let root = open(
        quests::root_source().with(
            "data/scenes/two.json",
            r#"{"dusk": {"cues": {"b": {"speaker": "owl", "text": ["Hoot."]}}}}"#,
        ),
        &mut sources,
    );
    let mut ov = MemorySource::new("scene-mod")
        .with("mod.json", manifest("scene-mod", "overlay", json!({})));
    for (file, body) in dir_files {
        ov = ov.with(&format!("patches/data/scenes/{file}"), body.to_string());
    }
    let ov_pack = open(ov, &mut sources);
    let mut content = load(
        &quests_spec,
        &[&root, &ov_pack],
        &LoadOptions::default(),
        &mut sources,
    )
    .expect("dir patch loads");
    let loaded_scenes = content.doc("scenes", &mut sources).expect("scenes");
    assert_eq!(loaded_scenes, &edited_scenes);
    let mut root_content = load(
        &quests_spec,
        &[&root],
        &LoadOptions::default(),
        &mut sources,
    )
    .unwrap();
    ensure_shareable(
        &quests_spec,
        &ov_pack,
        &root,
        &mut root_content,
        Derived::Refuse,
        &mut sources,
    )
    .expect("merged-dir shorthand edit is shareable");
}

#[test]
fn diff_doc_handles_site_rows_root_family_assets_and_nullable_containers() {
    let entries_table = TableSpec {
        name: Some("entries".into()),
        key: KeyTy::str(16),
        encoding: Encoding::MapObject,
        rows: Rows::Uniform(Ty::Struct(entry_struct())),
        add: true,
        delete: true,
        min_rows: 0,
        max_rows: None,
    };
    let map_doc = StructTy::of(vec![
        ("title", FieldDef::req(str_ty(16))),
        ("art", FieldDef::opt(str_ty(32))),
    ]);
    let nullable_doc = StructTy::of(vec![
        ("title", FieldDef::req(str_ty(16))),
        (
            "sys",
            FieldDef::opt(Ty::Nullable(Box::new(Ty::Struct(StructTy::of(vec![(
                "messages",
                FieldDef::req(map_table(Ty::Struct(entry_struct()))),
            )]))))),
        ),
        (
            "opt_table",
            FieldDef::opt(Ty::Nullable(Box::new(map_table(
                Ty::Struct(entry_struct()),
            )))),
        ),
        (
            "opt_rows",
            FieldDef::opt(map_table(Ty::Nullable(Box::new(
                Ty::Struct(entry_struct()),
            )))),
        ),
        (
            "stable_rows",
            FieldDef::opt(Ty::Table(Box::new(TableSpec {
                name: None,
                key: KeyTy::int(2),
                encoding: Encoding::KeyedArray {
                    key_fields: vec!["id".into()],
                    order: Order::Stable,
                },
                rows: Rows::Uniform(Ty::Struct(entry_struct())),
                add: true,
                delete: true,
                min_rows: 0,
                max_rows: None,
            }))),
        ),
    ]);
    let pack = PackSpec {
        docs: BTreeMap::from([
            (
                "rows".into(),
                DocSpec {
                    root: Ty::Table(Box::new(entries_table)),
                    floats: FloatPolicy::Disallow,
                    layout: Layout::File,
                    extras: Extras::Refuse,
                },
            ),
            (
                "maps".into(),
                DocSpec {
                    root: Ty::Struct(map_doc),
                    floats: FloatPolicy::Disallow,
                    layout: Layout::File,
                    extras: Extras::KeepFromRoot,
                },
            ),
            (
                "nullable".into(),
                DocSpec {
                    root: Ty::Struct(nullable_doc),
                    floats: FloatPolicy::Disallow,
                    layout: Layout::File,
                    extras: Extras::Refuse,
                },
            ),
        ]),
        budgets: Vec::new(),
    };
    let spec = ContentSpec::builder(pack)
        .file("rows", "data/rows.json")
        .optional("rows")
        .each_file("maps", "maps", "json")
        .optional("maps")
        .file("nullable", "data/nullable.json")
        .optional("nullable")
        .codec(Site::Rows("entries".into()), quests::SayEntry)
        .codec(Site::Root("maps".into()), RouteRootCodec)
        .codec(quests::nested("nullable", "sys/messages"), quests::SayEntry)
        .codec(quests::nested("nullable", "opt_table"), quests::SayEntry)
        .codec(quests::nested("nullable", "opt_rows"), quests::SayEntry)
        .codec(quests::nested("nullable", "stable_rows"), quests::SayEntry)
        .build()
        .expect("valid spec");

    let empty_root =
        || MemorySource::new("root").with("mod.json", manifest("base", "base", json!({})));

    // 1. Site::Rows
    let wire = assert_patch_round_trips(
        &spec,
        empty_root(),
        "data/rows.json",
        "rows",
        json!({"a": {"speaker": "s", "text": ["Old"]}}),
        json!({"a": {"speaker": "s", "text": ["A", "B"]}}),
        &BTreeMap::new(),
    );
    assert_eq!(wire, DocWire::File(json!({"a": {"say": "A|B"}})));

    // 2. Site::Root family member with `CodecCx::doc`, `CodecCx::layer` from `layer`, and `KeepFromRoot` extras
    let assets = BTreeMap::from([(RelPath::parse("maps/painted.png").unwrap(), 1usize)]);
    let wire = assert_patch_round_trips(
        &spec,
        empty_root(),
        "maps/town.json",
        "maps/town.json",
        json!({"title": "Town", "_build_tag": 4096}),
        json!({"title": "New Town", "art": "maps/painted.png", "_build_tag": 4096}),
        &assets,
    );
    assert_eq!(
        wire,
        DocWire::File(json!({"title": "New Town", "route": "painted"}))
    );

    // 3. Altered `KeepFromRoot` extra fails diff_doc with UnknownField.
    let map_spec = &spec.pack().docs["maps"];
    let b_node = decode_doc(
        map_spec,
        &DocWire::File(json!({"title": "Town", "_build_tag": 4096})),
    )
    .unwrap();
    let e_node = decode_doc(
        map_spec,
        &DocWire::File(json!({"title": "Town", "_build_tag": 8192})),
    )
    .unwrap();
    let err = spec
        .diff_doc(
            "maps/town.json",
            &b_node,
            &e_node,
            &BTreeSet::new(),
            1,
            &assets,
        )
        .expect_err("changed extra refused");
    assert!(matches!(
        &*err.kind,
        KitPackErrorKind::Patch(PatchErrorKind::UnknownField(f)) if f == "_build_tag"
    ));

    // 4. Nullable nested containers when present -> shorthand, and when replaced whole ($replace) -> no shorthand inside $replace!
    let base_null = json!({
        "title": "N",
        "sys": {"messages": {"ok": {"speaker": "s", "text": ["1"]}}},
        "opt_table": {"t": {"speaker": "s", "text": ["2"]}},
        "opt_rows": {"r": {"speaker": "s", "text": ["3"]}, "was_null": null},
        "stable_rows": [
            {"id": 1, "speaker": "a", "text": ["One"]},
            {"id": 2, "speaker": "b", "text": ["Two"]}
        ]
    });
    let edited_null = json!({
        "title": "N",
        "sys": {"messages": {"ok": {"speaker": "s", "text": ["X", "Y"]}}},
        "opt_table": {"t": {"speaker": "s", "text": ["T2"]}},
        "opt_rows": {"r": {"speaker": "s", "text": ["R3"]}, "was_null": {"speaker": "w", "text": ["FromNull"]}},
        "stable_rows": [
            {"id": 2, "speaker": "b", "text": ["Reordered"]},
            {"id": 1, "speaker": "a", "text": ["One"]}
        ]
    });
    let wire = assert_patch_round_trips(
        &spec,
        empty_root(),
        "data/nullable.json",
        "nullable",
        base_null.clone(),
        edited_null,
        &BTreeMap::new(),
    );
    let DocWire::File(val) = wire else { panic!() };
    assert_eq!(val["sys"]["messages"]["ok"], json!({"say": "X|Y"}));
    assert_eq!(val["opt_table"]["t"], json!({"say": "T2"}));
    assert_eq!(val["opt_rows"]["r"], json!({"say": "R3"}));
    // $replace from null and reordered Order::Stable table stay plain (never shorthands inside $replace).
    assert_eq!(
        val["opt_rows"]["was_null"],
        json!({"$replace": {"speaker": "w", "text": ["FromNull"]}})
    );
    assert!(val["stable_rows"].get("$replace").is_some());
    assert!(val["stable_rows"]["$replace"][0].get("say").is_none());

    // 5. Equal base == edited returns Ok(None); unknown doc, bare family spec name, and merged-dir single member path return UnknownDoc.
    assert_eq!(
        spec.diff_doc(
            "nullable",
            &decode_doc(
                &spec.pack().docs["nullable"],
                &DocWire::File(base_null.clone())
            )
            .unwrap(),
            &decode_doc(&spec.pack().docs["nullable"], &DocWire::File(base_null)).unwrap(),
            &BTreeSet::new(),
            1,
            &BTreeMap::new(),
        )
        .unwrap(),
        None
    );
    let q_spec = quests::content_spec();
    let dummy = Node::Struct(BTreeMap::new());
    for bad_doc in ["unknown", "data/scenes/one.json", "rooms"] {
        let err = q_spec
            .diff_doc(
                bad_doc,
                &dummy,
                &dummy,
                &BTreeSet::new(),
                1,
                &BTreeMap::new(),
            )
            .unwrap_err();
        assert!(
            matches!(&*err.kind, KitPackErrorKind::UnknownDoc { doc } if doc == bad_doc),
            "bad_doc={bad_doc}: {err:?}"
        );
    }
}

#[test]
fn diff_doc_handles_multi_codec_overlap_and_buggy_codec_fallback() {
    let pack = PackSpec {
        docs: BTreeMap::from([(
            "entries".into(),
            DocSpec {
                root: map_table(Ty::Struct(entry_struct())),
                floats: FloatPolicy::Disallow,
                layout: Layout::File,
                extras: Extras::Refuse,
            },
        )]),
        budgets: Vec::new(),
    };
    let row_spec = &pack.docs["entries"];
    let base = decode_doc(
        row_spec,
        &DocWire::File(json!({
            "non_overlap": {"speaker": "a", "text": ["Old"], "face": 0},
            "bang_first": {"speaker": "a", "text": ["Old"]},
            "say_second": {"speaker": "a", "text": ["Old"]},
            "say_unencodable": {"speaker": "a", "text": ["Old"]}
        })),
    )
    .unwrap();
    let edited = decode_doc(
        row_spec,
        &DocWire::File(json!({
            "non_overlap": {"speaker": "a", "text": ["Line1", "Line2"], "face": 1},
            "bang_first": {"speaker": "a", "text": ["!Alert"]},
            "say_second": {"speaker": "a", "text": ["Normal", "Split"]},
            "say_unencodable": {"speaker": "a", "text": ["Has|Pipe"]}
        })),
    )
    .unwrap();

    // Disjoint codecs (BangFirst + Say + Mood): non-overlapping `text` + `face` encode both cleanly;
    // overlapping `BangFirst` + `Say` gives BangFirst priority when it accepts `!Alert`, falls through to `Say`
    // for `["Normal", "Split"]`, and declines `["Has|Pipe"]` (which fails round-trip) back to plain `text`.
    let spec = ContentSpec::builder(pack.clone())
        .file("entries", "data/entries.json")
        .codec(
            Site::NestedRows {
                doc: "entries".into(),
                path: Vec::new(),
            },
            BangFirstCodec,
        )
        .codec(
            Site::NestedRows {
                doc: "entries".into(),
                path: Vec::new(),
            },
            quests::Say,
        )
        .codec(
            Site::NestedRows {
                doc: "entries".into(),
                path: Vec::new(),
            },
            MoodCodec,
        )
        .build()
        .expect("multi-codec spec");

    let DocWire::File(patch_val) = spec
        .diff_doc(
            "entries",
            &base,
            &edited,
            &BTreeSet::new(),
            1,
            &BTreeMap::new(),
        )
        .unwrap()
        .unwrap()
    else {
        panic!("file");
    };
    assert_eq!(
        patch_val["non_overlap"],
        json!({"say": "Line1|Line2", "mood": "glad"})
    );
    assert_eq!(patch_val["bang_first"], json!({"bang": "Alert"}));
    assert_eq!(patch_val["say_second"], json!({"say": "Normal|Split"}));
    assert_eq!(patch_val["say_unencodable"], json!({"text": ["Has|Pipe"]}));

    // Also prove load round-trips back to `edited` without ShorthandConflict!
    let loaded = load_patch_round_trip(
        &spec,
        MemorySource::new("root")
            .with("mod.json", manifest("base", "base", json!({})))
            .with(
                "data/entries.json",
                json!({
                    "non_overlap": {"speaker": "a", "text": ["Old"], "face": 0},
                    "bang_first": {"speaker": "a", "text": ["Old"]},
                    "say_second": {"speaker": "a", "text": ["Old"]},
                    "say_unencodable": {"speaker": "a", "text": ["Old"]}
                })
                .to_string(),
            ),
        &[("patches/data/entries.json", patch_val)],
        &[],
        &[],
        "entries",
    );
    assert_eq!(
        loaded,
        json!({
            "non_overlap": {"speaker": "a", "text": ["Line1", "Line2"], "face": 1},
            "bang_first": {"speaker": "a", "text": ["!Alert"]},
            "say_second": {"speaker": "a", "text": ["Normal", "Split"]},
            "say_unencodable": {"speaker": "a", "text": ["Has|Pipe"]}
        })
    );

    // Buggy codecs (empty map, key outside keys(), bad expand round-trip) fall back to plain diff and still round-trip.
    for mode in [BugMode::EmptyMap, BugMode::OutsideKey, BugMode::BadExpand] {
        let buggy_spec = ContentSpec::builder(pack.clone())
            .file("entries", "data/entries.json")
            .codec(
                Site::NestedRows {
                    doc: "entries".into(),
                    path: Vec::new(),
                },
                BuggyCodec(mode),
            )
            .build()
            .unwrap();
        let DocWire::File(plain) = buggy_spec
            .diff_doc(
                "entries",
                &base,
                &edited,
                &BTreeSet::new(),
                1,
                &BTreeMap::new(),
            )
            .unwrap()
            .unwrap()
        else {
            panic!();
        };
        assert_eq!(plain["say_second"], json!({"text": ["Normal", "Split"]}));
    }
}

fn keyed_rows(row: StructTy) -> FieldDef {
    FieldDef::opt(Ty::Table(Box::new(TableSpec {
        name: None,
        key: KeyTy::int(2),
        encoding: Encoding::KeyedArray {
            key_fields: vec!["id".into()],
            order: Order::Stable,
        },
        rows: Rows::Uniform(Ty::Struct(row)),
        add: true,
        delete: true,
        min_rows: 0,
        max_rows: None,
    })))
}

fn defaulted_family() -> ContentSpec {
    let rows = keyed_rows(StructTy::of(vec![(
        "origin",
        FieldDef::opt(Ty::Int { min: 0, max: 9 })
            .read_only()
            .with_default(json!(0)),
    )]));
    let doc = DocSpec {
        root: Ty::Struct(StructTy::of(vec![
            ("tag", FieldDef::opt(str_ty(8)).with_default(json!("t"))),
            ("rows", rows),
        ])),
        floats: FloatPolicy::Disallow,
        layout: Layout::File,
        extras: Extras::Refuse,
    };
    ContentSpec::builder(PackSpec {
        docs: BTreeMap::from([("maps".into(), doc)]),
        budgets: Vec::new(),
    })
    .each_file("maps", "maps", "json")
    .open_family("maps")
    .build()
    .unwrap()
}

#[test]
fn added_doc_reports_an_omitted_default_as_missing() {
    let spec = defaulted_family();
    for (input, field, pointer) in [
        (json!({}), "tag", "/tag"),
        (
            json!({"tag":"t","rows":[{"id":80}]}),
            "origin",
            "/rows/0/origin",
        ),
    ] {
        let added = decode_doc(&spec.pack().docs["maps"], &DocWire::File(input)).unwrap();
        let err = spec
            .added_doc("maps/new.json", &added, &BTreeSet::new())
            .unwrap_err();
        assert_eq!(err.pointer(), pointer);
        assert!(
            matches!(&*err.kind, KitPackErrorKind::Patch(PatchErrorKind::MissingField(name)) if name == field),
            "{err:?}"
        );
    }
}

#[test]
fn added_doc_prefers_a_supplied_bad_value_to_an_earlier_omitted_default() {
    let spec = defaulted_family();
    let input = json!({"tag":"t", "rows":[{"id":80}, {"id":37, "origin":1}]});
    let added = decode_doc(&spec.pack().docs["maps"], &DocWire::File(input)).unwrap();
    let err = spec
        .added_doc("maps/new.json", &added, &BTreeSet::new())
        .unwrap_err();
    assert_eq!(err.pointer(), "/rows/1/origin");
    assert!(
        matches!(&*err.kind, KitPackErrorKind::Patch(PatchErrorKind::UnwritableChanged(name)) if name == "origin")
    );
}

#[test]
fn added_doc_encodes_open_family_drops_defaults_and_refuses_extras_or_unwritable() {
    let item_struct = StructTy::of(vec![("name", FieldDef::req(str_ty(16)))]);
    let map_root = StructTy::of(vec![
        ("name", FieldDef::req(str_ty(16))),
        ("rows", keyed_rows(item_struct.clone())),
        (
            "stamped",
            keyed_rows(StructTy::of(vec![(
                "stamp",
                FieldDef::req(str_ty(16)).read_only(),
            )])),
        ),
        (
            "format_version",
            FieldDef::req(Ty::Int { min: 1, max: 10 })
                .read_only()
                .with_default(json!(5)),
        ),
        (
            "secret_flag",
            FieldDef::opt(Ty::Bool)
                .gated("secret")
                .with_default(json!(false)),
        ),
        (
            "items",
            FieldDef::req(Ty::List {
                item: Box::new(Ty::Struct(item_struct)),
                max_items: 8,
            }),
        ),
    ]);
    let pack = PackSpec {
        docs: BTreeMap::from([
            (
                "maps".into(),
                DocSpec {
                    root: Ty::Struct(map_root),
                    floats: FloatPolicy::Disallow,
                    layout: Layout::File,
                    extras: Extras::KeepFromRoot,
                },
            ),
            (
                "closed".into(),
                DocSpec {
                    root: Ty::Struct(StructTy::of(vec![("name", FieldDef::req(str_ty(16)))])),
                    floats: FloatPolicy::Disallow,
                    layout: Layout::File,
                    extras: Extras::Refuse,
                },
            ),
            (
                "single".into(),
                DocSpec {
                    root: Ty::Struct(StructTy::of(vec![("name", FieldDef::req(str_ty(16)))])),
                    floats: FloatPolicy::Disallow,
                    layout: Layout::File,
                    extras: Extras::Refuse,
                },
            ),
            (
                "req_no_default".into(),
                DocSpec {
                    root: Ty::Struct(StructTy::of(vec![(
                        "stamp",
                        FieldDef::req(str_ty(16)).read_only(),
                    )])),
                    floats: FloatPolicy::Disallow,
                    layout: Layout::File,
                    extras: Extras::Refuse,
                },
            ),
        ]),
        budgets: Vec::new(),
    };
    let spec = ContentSpec::builder(pack)
        .each_file("maps", "maps", "json")
        .open_family("maps")
        .each_file("closed", "closed", "json")
        .file("single", "data/single.json")
        .each_file("req_no_default", "req", "json")
        .open_family("req_no_default")
        .build()
        .expect("spec");

    let maps_spec = &spec.pack().docs["maps"];
    let valid_new = decode_doc(
        maps_spec,
        &DocWire::File(json!({
            "name": "NewTown",
            "format_version": 5,
            "secret_flag": false,
            "items": [{"name": "Potion"}]
        })),
    )
    .unwrap();
    // Both family spec name and member path work, drop default read-only/gated fields, and round-trip through loader::load!
    let wired = spec
        .added_doc("maps/new_town.json", &valid_new, &BTreeSet::new())
        .expect("added_doc");
    assert_eq!(
        wired,
        json!({"name": "NewTown", "items": [{"name": "Potion"}]})
    );
    let by_spec = spec
        .added_doc("maps", &valid_new, &BTreeSet::new())
        .expect("added_doc by spec");
    assert_eq!(by_spec, wired);

    let loaded = load_patch_round_trip(
        &spec,
        MemorySource::new("root")
            .with("mod.json", manifest("base", "base", json!({})))
            .with(
                "maps/start.json",
                json!({"name": "Start", "format_version": 5, "items": []}).to_string(),
            )
            .with("closed/one.json", json!({"name": "One"}).to_string())
            .with("data/single.json", json!({"name": "Single"}).to_string())
            .with("req/one.json", json!({"stamp": "vanilla"}).to_string()),
        &[("patches/maps/new_town.json", wired)],
        &[],
        &[],
        "maps/new_town.json",
    );
    assert_eq!(
        loaded,
        json!({"name": "NewTown", "format_version": 5, "secret_flag": false, "items": [{"name": "Potion"}]})
    );

    // Capability-gated field with non-default value succeeds when cap is held and refuses otherwise.
    let cap_new = decode_doc(
        maps_spec,
        &DocWire::File(json!({
            "name": "Secret",
            "format_version": 5,
            "secret_flag": true,
            "items": []
        })),
    )
    .unwrap();
    let err = spec
        .added_doc("maps/secret.json", &cap_new, &BTreeSet::new())
        .unwrap_err();
    assert_eq!(err.pointer(), "/secret_flag");
    assert!(matches!(
        &*err.kind,
        KitPackErrorKind::Patch(PatchErrorKind::UnwritableChanged(_))
    ));
    let cap_wired = spec
        .added_doc(
            "maps/secret.json",
            &cap_new,
            &BTreeSet::from(["secret".into()]),
        )
        .expect("cap granted");
    assert_eq!(cap_wired["secret_flag"], json!(true));

    // Locate both unwritable values and root-only extras in the author's input.
    for (field, pointer, bad_json) in [
        (
            "format_version",
            "/format_version",
            json!({"name": "BadVer", "format_version": 4, "secret_flag": false, "items": []}),
        ),
        (
            "_crc",
            "/_crc",
            json!({"name": "Extra", "format_version": 5, "secret_flag": false, "_crc": "abcd", "items": []}),
        ),
        (
            "_entry_crc",
            "/items/0/_entry_crc",
            json!({"name": "ListUndec", "format_version": 5, "secret_flag": false, "items": [{"name": "X", "_entry_crc": 12}]}),
        ),
        (
            "a/b~c",
            "/items/1/a~1b~0c",
            json!({"name": "Escaped", "format_version": 5, "secret_flag": false, "items": [{"name": "X"}, {"name": "Y", "a/b~c": null}]}),
        ),
        (
            "origin",
            "/rows/1/origin",
            json!({"name": "Sparse", "format_version": 5, "secret_flag": false, "items": [],
                "rows": [{"id": 80, "name": "X"}, {"id": 37, "name": "Y", "origin": 1}]}),
        ),
    ] {
        let bad_node = decode_doc(maps_spec, &DocWire::File(bad_json.clone())).unwrap();
        let err = spec
            .added_doc("maps/bad.json", &bad_node, &BTreeSet::new())
            .unwrap_err();
        assert!(
            matches!(
                &*err.kind,
                KitPackErrorKind::Patch(PatchErrorKind::UnwritableChanged(name)) if name == field
            ),
            "expected UnwritableChanged for {bad_json}: {err:?}"
        );
        assert_eq!(err.pointer(), pointer);
    }

    // Manually constructed node with out-of-range writable field is refused by decode_added.
    let bad_list = Node::Struct(BTreeMap::from([
        ("name".into(), Node::Prim(json!("Bad"))),
        ("format_version".into(), Node::Prim(json!(5))),
        ("secret_flag".into(), Node::Prim(json!(false))),
        (
            "items".into(),
            Node::List(vec![Node::Struct(BTreeMap::from([(
                "name".into(),
                Node::Prim(json!("WayTooLongNamePast16Chars")),
            )]))]),
        ),
    ]));
    let err = spec
        .added_doc("maps/badlen.json", &bad_list, &BTreeSet::new())
        .unwrap_err();
    assert!(matches!(
        &*err.kind,
        KitPackErrorKind::Patch(PatchErrorKind::TooLong)
    ));
    assert_eq!(err.pointer(), "/items/0/name");

    // A missing writable field is still a shape error.
    let err = spec
        .added_doc(
            "maps/empty.json",
            &Node::Struct(BTreeMap::new()),
            &BTreeSet::new(),
        )
        .unwrap_err();
    assert!(
        matches!(&*err.kind, KitPackErrorKind::Patch(PatchErrorKind::MissingField(name)) if name == "items")
    );
    assert_eq!(err.pointer(), "/items");

    // A genuinely absent field also uses the row position, even when
    // validation reports the logical table key after decoding.
    let mut stamped = decode_doc(
        maps_spec,
        &DocWire::File(json!({
            "name": "Stamped", "format_version": 5, "secret_flag": false, "items": [],
            "stamped": [{"id": 37, "stamp": "original"}]
        })),
    )
    .unwrap();
    let err = spec
        .added_doc("maps/stamped.json", &stamped, &BTreeSet::new())
        .unwrap_err();
    assert_eq!(err.pointer(), "/stamped/0/stamp");
    assert!(
        matches!(&*err.kind, KitPackErrorKind::Patch(PatchErrorKind::UnwritableChanged(name)) if name == "stamp")
    );
    let Node::Struct(fields) = &mut stamped else {
        unreachable!()
    };
    let Some(Node::Table(rows)) = fields.get_mut("stamped") else {
        unreachable!()
    };
    *rows.rows.values_mut().next().unwrap() = Node::Struct(BTreeMap::new());
    let err = spec
        .added_doc("maps/stamped.json", &stamped, &BTreeSet::new())
        .unwrap_err();
    assert_eq!(err.pointer(), "/stamped/0/stamp");
    assert!(
        matches!(&*err.kind, KitPackErrorKind::Patch(PatchErrorKind::MissingField(name)) if name == "stamp")
    );

    // Required read-only field with no default refused.
    let req_node = decode_doc(
        &spec.pack().docs["req_no_default"],
        &DocWire::File(json!({"stamp": "mod"})),
    )
    .unwrap();
    let err = spec
        .added_doc("req/new.json", &req_node, &BTreeSet::new())
        .unwrap_err();
    assert_eq!(err.pointer(), "/stamp");
    assert!(matches!(
        &*err.kind,
        KitPackErrorKind::Patch(PatchErrorKind::UnwritableChanged(name)) if name == "stamp"
    ));

    // Closed family and non-family single doc refused with AddNotAllowed; unknown doc refused with UnknownDoc.
    let single_node = decode_doc(
        &spec.pack().docs["single"],
        &DocWire::File(json!({"name": "X"})),
    )
    .unwrap();
    for doc in ["closed", "closed/new.json", "single", "data/single.json"] {
        let err = spec
            .added_doc(doc, &single_node, &BTreeSet::new())
            .unwrap_err();
        assert!(
            matches!(
                &*err.kind,
                KitPackErrorKind::Patch(PatchErrorKind::AddNotAllowed)
            ),
            "doc={doc}: {err:?}"
        );
    }
    let err = spec
        .added_doc("missing", &single_node, &BTreeSet::new())
        .unwrap_err();
    assert!(matches!(&*err.kind, KitPackErrorKind::UnknownDoc { .. }));
}

#[test]
fn shareability_allows_shorthands_and_refuses_plain_lists_and_complete_shorthands() {
    let mut sources = SourceMap::new();
    let spec = quests::content_spec();
    let root = open(quests::root_source(), &mut sources);
    let mut root_content = load(&spec, &[&root], &LoadOptions::default(), &mut sources).unwrap();

    // 1. Shorthand edits (nested record, shorthand `$add`, root/family, merged-dir) pass strict sharing with 0 notices.
    let good = open(
        overlay(
            "good-shorthands",
            json!({}),
            &[
                (
                    "patches/data/quests.json",
                    r#"{"trees": {"1": {"entries": {"greet": {"say": "Hello|World"}, "$add": {"extra": {"speaker": "kid", "say": "Hi"}}}}}}"#,
                ),
                (
                    "patches/rooms/hall.json",
                    r#"{"notes": {"sign": {"say": "Open."}}}"#,
                ),
                (
                    "patches/data/scenes/one.json",
                    r#"{"dawn": {"cues": {"a": {"say": "Morning!"}}}}"#,
                ),
            ],
        ),
        &mut sources,
    );
    let notes = ensure_shareable(
        &spec,
        &good,
        &root,
        &mut root_content,
        Derived::Refuse,
        &mut sources,
    )
    .expect("shorthands pass strict sharing");
    assert!(notes.is_empty(), "{notes:?}");

    // 2. Mixed shorthand + plain WholeRootList still catches the plain WholeRootList.
    let mixed = open(
        overlay(
            "mixed",
            json!({}),
            &[(
                "patches/data/quests.json",
                r#"{"trees": {"1": {"entries": {"greet": {"say": "Ok"}}, "steps": {"1": {"text": ["Rewritten list"]}}}}}"#,
            )],
        ),
        &mut sources,
    );
    let Err(ShareError::Refused { notices, .. }) = ensure_shareable(
        &spec,
        &mixed,
        &root,
        &mut root_content,
        Derived::Refuse,
        &mut sources,
    ) else {
        panic!("plain whole-list edit alongside shorthand must still be refused");
    };
    assert!(
        matches!(
            &notices[..],
            [ShareNotice::WholeRootList { file, .. }] if file.as_str() == "patches/data/quests.json"
        ),
        "{notices:?}"
    );

    // 3. `$replace` carrying a shorthand fails audit_shareability with located ShorthandWithoutBase.
    let bad_replace = open(
        overlay(
            "bad-replace",
            json!({}),
            &[(
                "patches/data/quests.json",
                r#"{"trees": {"1": {"entries": {"greet": {"$replace": {"speaker": "guard", "say": "Bad"}}}}}}"#,
            )],
        ),
        &mut sources,
    );
    let err: KitPackError =
        audit_shareability(&spec, &bad_replace, &root, &mut root_content, &mut sources)
            .expect_err("shorthand inside $replace refused");
    assert!(
        matches!(
            &*err.kind,
            KitPackErrorKind::ShorthandWithoutBase { codec: "say" }
        ),
        "{err:?}"
    );
    assert_eq!(err.pointer(), "/trees/1/entries/greet/$replace/say");
}

struct DocTagCodec;

impl ShorthandCodec for DocTagCodec {
    fn name(&self) -> &'static str {
        "tag"
    }
    fn keys(&self) -> &'static [&'static str] {
        &["tag"]
    }
    fn writes(&self) -> &'static [&'static str] {
        &["art"]
    }
    fn expand(
        &self,
        cx: &CodecCx<'_>,
        base: &Value,
        shorthand: &Map<String, Value>,
    ) -> Result<Value, CodecError> {
        let tag = shorthand
            .get("tag")
            .and_then(Value::as_str)
            .ok_or("bad tag")?;
        let mut out = base.clone();
        out["art"] = json!(format!("{}#{tag}", cx.doc));
        Ok(out)
    }
    fn encode(
        &self,
        cx: &CodecCx<'_>,
        _base: &Value,
        edited: &Value,
    ) -> Option<Map<String, Value>> {
        let prefix = format!("{}#", cx.doc);
        let tag = edited.get("art")?.as_str()?.strip_prefix(&prefix)?;
        Some(Map::from_iter([("tag".to_owned(), json!(tag))]))
    }
}

#[test]
fn diff_doc_uses_explicit_layer_and_family_member_path_as_codec_cx() {
    // B1 regression: Mod A (layer 1) supplies `assets/maps/painted.png`, and `export` (layer 2)
    // supplies NO assets. Calling `diff_doc` with explicit `layer = 2` must NOT guess layer 1
    // from `assets`, so `RouteRootCodec` declines (or emits plain) and `load` succeeds == edited.
    let map_doc = StructTy::of(vec![
        ("title", FieldDef::req(str_ty(16))),
        ("art", FieldDef::opt(str_ty(48))),
    ]);
    let pack = PackSpec {
        docs: BTreeMap::from([(
            "maps".into(),
            DocSpec {
                root: Ty::Struct(map_doc),
                floats: FloatPolicy::Disallow,
                layout: Layout::File,
                extras: Extras::Refuse,
            },
        )]),
        budgets: Vec::new(),
    };
    let map_spec = pack.docs["maps"].clone();
    let base_val = json!({"title": "Town"});
    let edited_val = json!({"title": "Town", "art": "maps/painted.png"});
    let base = decode_doc(&map_spec, &DocWire::File(base_val.clone())).unwrap();
    let edited = decode_doc(&map_spec, &DocWire::File(edited_val)).unwrap();

    let route_spec = ContentSpec::builder(pack.clone())
        .each_file("maps", "maps", "json")
        .codec(Site::Root("maps".into()), RouteRootCodec)
        .build()
        .unwrap();
    let assets_from_mod_a = BTreeMap::from([(RelPath::parse("maps/painted.png").unwrap(), 1usize)]);
    let DocWire::File(patch_l2) = route_spec
        .diff_doc(
            "maps/town.json",
            &base,
            &edited,
            &BTreeSet::new(),
            2,
            &assets_from_mod_a,
        )
        .unwrap()
        .unwrap()
    else {
        panic!("file");
    };
    assert_eq!(patch_l2, json!({"art": "maps/painted.png"}));

    let mut sources = SourceMap::new();
    let root = open(
        MemorySource::new("root")
            .with("mod.json", manifest("base", "base", json!({})))
            .with("maps/town.json", base_val.to_string()),
        &mut sources,
    );
    let mod_a = open(
        MemorySource::new("mod-a")
            .with("mod.json", manifest("mod-a", "overlay", json!({})))
            .with("assets/maps/painted.png", b"painted"),
        &mut sources,
    );
    let export_l2 = open(
        overlay(
            "export-l2",
            json!({"load_after": ["mod-a"]}),
            &[("patches/maps/town.json", &patch_l2.to_string())],
        ),
        &mut sources,
    );
    let mut content = load(
        &route_spec,
        &[&root, &mod_a, &export_l2],
        &LoadOptions::default(),
        &mut sources,
    )
    .expect("3-pack load succeeds at layer 2");
    assert_eq!(
        content.doc("maps/town.json", &mut sources).unwrap(),
        &edited
    );

    // When `export` IS layer 1 supplying the asset, `layer = 1` encodes via RouteRootCodec.
    let DocWire::File(patch_l1) = route_spec
        .diff_doc(
            "maps/town.json",
            &base,
            &edited,
            &BTreeSet::new(),
            1,
            &assets_from_mod_a,
        )
        .unwrap()
        .unwrap()
    else {
        panic!("file");
    };
    assert_eq!(patch_l1, json!({"route": "painted"}));

    // B2 regression: bare family spec name is refused (`UnknownDoc`), and member path passes
    // exact `CodecCx::doc` matching `loader::load` when encoding `cx.doc`-dependent values.
    let tag_spec = ContentSpec::builder(pack)
        .each_file("maps", "maps", "json")
        .codec(Site::Root("maps".into()), DocTagCodec)
        .build()
        .unwrap();
    let err = tag_spec
        .diff_doc(
            "maps",
            &base,
            &edited,
            &BTreeSet::new(),
            1,
            &BTreeMap::new(),
        )
        .unwrap_err();
    assert!(matches!(
        &*err.kind,
        KitPackErrorKind::UnknownDoc { doc } if doc == "maps"
    ));

    let tag_edited = decode_doc(
        &map_spec,
        &DocWire::File(json!({"title": "Town", "art": "maps/town.json#x"})),
    )
    .unwrap();
    let DocWire::File(tag_patch) = tag_spec
        .diff_doc(
            "maps/town.json",
            &base,
            &tag_edited,
            &BTreeSet::new(),
            1,
            &BTreeMap::new(),
        )
        .unwrap()
        .unwrap()
    else {
        panic!("file");
    };
    assert_eq!(tag_patch, json!({"tag": "x"}));

    let tag_export = open(
        overlay(
            "tag-export",
            json!({}),
            &[("patches/maps/town.json", &tag_patch.to_string())],
        ),
        &mut sources,
    );
    let mut tag_loaded = load(
        &tag_spec,
        &[&root, &tag_export],
        &LoadOptions::default(),
        &mut sources,
    )
    .expect("tag export loads");
    assert_eq!(
        tag_loaded.doc("maps/town.json", &mut sources).unwrap(),
        &tag_edited
    );
}
