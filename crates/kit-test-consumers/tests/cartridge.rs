//! The cartridge consumer: dense tables, control-coded dialogue and palette
//! shorthands, the read-only build manifest, save isolation and the
//! shareability guard.

mod common;

use common::*;
use kit_diag::SourceMap;
use kit_pack::codec::{CodecCx, RoundTrip, ShorthandCodec, round_trip};
use kit_pack::compose::{DocWire, decode_doc};
use kit_pack::error::{PatchErrorKind, Seg};
use kit_pack::key::Key;
use kit_pack::loader::{Content, LoadOptions, load};
use kit_pack::manifest::PackKind;
use kit_pack::report::{KitPackErrorKind, Report};
use kit_pack::saves::{SaveCause, SaveScope, save_plan};
use kit_pack::share::{Derived, ShareError, ShareNotice, ensure_shareable};
use kit_pack::source::{MemorySource, RelPath};
use kit_test_consumers::cartridge::codecs::{
    DialogueCodec, DialogueError, PaletteCodec, PaletteError,
};
use kit_test_consumers::cartridge::{CartridgeExt, Item, PRESENTATION, content_spec};
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};

const SHA: &str = "0123456789abcdef0123456789abcdef01234567";

fn root_files(kind: &str) -> MemorySource {
    MemorySource::new("root")
        .with("mod.json", manifest("base", kind, &json!({})))
        .with(
            "manifest.json",
            json!({"source_digest": SHA, "tool": "extract 1.0", "title": "Example"}).to_string(),
        )
        .with(
            "data/items.json",
            r#"[
  {"name": "Torch", "price": 8, "kind": "tool"},
  {"name": "Knife", "price": 30, "kind": "weapon"},
  {"name": "Vest", "price": 50, "kind": "armor"}
]"#,
        )
        .with(
            "data/dialogue.json",
            json!([
                {
                    "speaker": "elder",
                    "parts": [
                        {"op": "face", "arg": 3},
                        {"text": "Welcome to the village."},
                        {"op": "break"},
                        {"text": "Rest a while."}
                    ],
                    "screens": [{"lines": ["Welcome to the village.", "Rest a while."], "end": "end"}],
                    "text": "Welcome to the village.\nRest a while."
                },
                {
                    "parts": [{"text": "The door is locked."}],
                    "screens": [{"lines": ["The door is locked."], "end": "end"}],
                    "text": "The door is locked."
                }
            ])
            .to_string(),
        )
        .with(
            "maps/village.json",
            r#"{"name": "village", "music": 4, "tiles": [[1, 2], [3, 4]]}"#,
        )
        .with(
            "maps/cave.json",
            r#"{"name": "cave", "music": 9, "tiles": [[0]],
                "art_redirects": {"maps/cave.png": "maps/cave.index.png"}}"#,
        )
        .with("maps/village.png", b"art".to_vec())
        .with("maps/village.index.png", b"index".to_vec())
        .with("maps/cave.png", b"cave art".to_vec())
        .with("maps/cave.index.png", b"cave index".to_vec())
}

fn run_with(
    root_kind: &str,
    overlays: Vec<MemorySource>,
    all: bool,
) -> (Result<Content, Report>, SourceMap) {
    let mut sources = SourceMap::new();
    let mut packs = vec![open::<CartridgeExt>(root_files(root_kind), &mut sources)];
    for o in overlays {
        packs.push(open(o, &mut sources));
    }
    let refs: Vec<_> = packs.iter().collect();
    let result = load(
        &content_spec(),
        &refs,
        &LoadOptions::default(),
        &mut sources,
    )
    .and_then(|mut content| {
        if all {
            content.compose_all(&mut sources)?;
        }
        Ok(content)
    });
    (result, sources)
}

fn run(overlays: Vec<MemorySource>) -> (Result<Content, Report>, SourceMap) {
    run_with("base", overlays, false)
}

fn patch(id: &str, path: &str, body: &Value) -> MemorySource {
    overlay(id, &json!({}), &[(path, &body.to_string())])
}

fn dialogue(body: &Value) -> MemorySource {
    patch("words", "patches/data/dialogue.json", body)
}

fn patch_kind(overlays: Vec<MemorySource>) -> PatchErrorKind {
    let (result, _) = run_with("base", overlays, true);
    let report = result.expect_err("refused");
    match only(&report) {
        KitPackErrorKind::Patch(kind) => kind.clone(),
        other => panic!("patch error expected, got {other:?}"),
    }
}

fn shorthand_error<E: std::error::Error + Clone + 'static>(overlays: Vec<MemorySource>) -> E {
    let (result, _) = run_with("base", overlays, true);
    let report = result.expect_err("refused");
    let KitPackErrorKind::Shorthand(e) = only(&report) else {
        panic!("shorthand error expected: {}", report.errors[0])
    };
    e.downcast_ref::<E>()
        .expect("the codec's own error type")
        .clone()
}

#[test]
fn the_spec_is_valid_and_base_maps_load_only_on_request() {
    let (result, mut sources) = run(Vec::new());
    let mut content = result.expect("loads");
    let items: Vec<(Key, Item)> = content.rows("items").expect("items decode");
    assert_eq!(items.len(), 3);
    assert_eq!(items[2].0, Key::int(2));
    assert_eq!(items[2].1.name, "Vest");
    assert_eq!(parses(&sources, "root", "maps/cave.json"), 0);
    content
        .doc("maps/cave.json", &mut sources)
        .expect("composes");
    assert_eq!(parses(&sources, "root", "maps/cave.json"), 1);
    assert_eq!(parses(&sources, "root", "maps/village.json"), 0);
    assert_eq!(
        parses(&sources, "root", "maps/cave.png"),
        0,
        "art is never parsed"
    );
}

#[test]
fn dense_tables_append_only_at_the_end_and_never_delete() {
    let lamp = json!({"name": "Lamp", "price": 12, "kind": "tool"});
    let (result, _) = run(vec![patch(
        "more",
        "patches/data/items.json",
        &json!({"$add": {"3": lamp}, "1": {"price": 25}}),
    )]);
    let items: Vec<(Key, Item)> = result.expect("loads").rows("items").expect("decode");
    assert_eq!(items.len(), 4);
    assert_eq!(items[1].1.price, 25);
    assert_eq!(items[3].1.name, "Lamp");

    let gap = patch(
        "gap",
        "patches/data/items.json",
        &json!({"$add": {"5": lamp}}),
    );
    assert_eq!(patch_kind(vec![gap]), PatchErrorKind::DenseGap);
    let gone = patch("gone", "patches/data/items.json", &json!({"$delete": [2]}));
    assert_eq!(patch_kind(vec![gone]), PatchErrorKind::DeleteNotAllowed);
    let line = json!({"parts": [], "screens": [], "text": ""});
    assert_eq!(
        patch_kind(vec![dialogue(&json!({"$add": {"2": line}}))]),
        PatchErrorKind::AddNotAllowed
    );
    let bad_kind = patch(
        "odd",
        "patches/data/items.json",
        &json!({"0": {"kind": "gem"}}),
    );
    assert_eq!(patch_kind(vec![bad_kind]), PatchErrorKind::UnknownEnum);
}

#[test]
fn dialogue_replace_rewrites_segments_pages_and_text_together() {
    let (result, _) = run(vec![dialogue(
        &json!({"0": {"replace": [["village", "hamlet"]]}}),
    )]);
    let content = result.expect("loads");
    let row = &file_value(content.value("dialogue"))[0];
    assert_eq!(row["parts"][1]["text"], "Welcome to the hamlet.");
    assert_eq!(row["screens"][0]["lines"][0], "Welcome to the hamlet.");
    assert_eq!(row["text"], "Welcome to the hamlet.\nRest a while.");
    assert_eq!(
        row["speaker"], "elder",
        "fields outside the codec untouched"
    );
    let path = [
        Seg::Doc("dialogue".into()),
        Seg::Key(Key::int(0)),
        Seg::Field("text".into()),
    ];
    let ledger = content.ledger().expect("provenance on");
    let writer = ledger.last_writer(&path).and_then(|w| content.writer(w));
    assert_eq!(writer.map(|p| p.as_str()), Some("words"));
}

#[test]
fn dialogue_errors_are_the_codecs_own_types() {
    let cases = [
        (
            json!({"replace": [["dragon", "wyrm"]]}),
            DialogueError::NoMatch {
                index: 0,
                old: "dragon".into(),
            },
        ),
        (
            json!({"replace": [["", "x"]]}),
            DialogueError::EmptyOld { index: 0 },
        ),
        (
            json!({"replace": [["a"]]}),
            DialogueError::ReplaceShape { index: Some(0) },
        ),
        (
            json!({"replace": [["village", "x"]], "lines": ["y"]}),
            DialogueError::BothShorthands,
        ),
        (json!({"lines": []}), DialogueError::LinesShape),
        (
            json!({"lines": ["a"], "keep_face": 1}),
            DialogueError::KeepFace,
        ),
    ];
    for (edit, expected) in cases {
        let got: DialogueError = shorthand_error(vec![dialogue(&json!({"0": edit}))]);
        assert_eq!(got, expected, "{edit}");
    }
}

#[test]
fn dialogue_lines_keep_the_portrait_unless_told_not_to() {
    let screens = json!([["One."], ["Two.", "Three."]]);
    let (result, _) = run(vec![dialogue(&json!({"0": {"lines": screens}}))]);
    let row = file_value(result.expect("loads").value("dialogue"))[0].clone();
    assert_eq!(
        row["parts"],
        json!([
            {"op": "face", "arg": 3}, {"text": "One."}, {"op": "pause"},
            {"text": "Two."}, {"op": "break"}, {"text": "Three."}
        ])
    );
    assert_eq!(row["screens"][0]["end"], "wait");
    assert_eq!(row["screens"][1]["end"], "end");
    assert_eq!(row["text"], "One.\nTwo.\nThree.");

    let (result, _) = run(vec![dialogue(
        &json!({"0": {"lines": ["Only."], "keep_face": false}}),
    )]);
    let row = file_value(result.expect("loads").value("dialogue"))[0].clone();
    assert_eq!(row["parts"], json!([{"text": "Only."}]));
}

fn cx<'a>(doc: &'a str, assets: &'a BTreeMap<RelPath, usize>) -> CodecCx<'a> {
    CodecCx {
        doc,
        key: None,
        layer: 1,
        assets,
    }
}

#[test]
fn dialogue_codec_round_trips_and_picks_the_smallest_shorthand() {
    let (result, _) = run(Vec::new());
    let base = file_value(result.expect("loads").value("dialogue"))[0].clone();
    let assets = BTreeMap::new();
    let cx = cx("dialogue", &assets);

    let mut renamed = base.clone();
    renamed["parts"][1]["text"] = json!("Welcome to the hamlet.");
    renamed["screens"][0]["lines"][0] = json!("Welcome to the hamlet.");
    renamed["text"] = json!("Welcome to the hamlet.\nRest a while.");
    assert_eq!(
        round_trip(&DialogueCodec, &cx, &base, &renamed),
        RoundTrip::Exact(
            json!({"replace": [["village", "hamlet"]]})
                .as_object()
                .cloned()
                .unwrap()
        )
    );

    let lines = json!({"lines": ["Hi."]});
    let relined = DialogueCodec
        .expand(&cx, &base, lines.as_object().unwrap())
        .expect("expands");
    assert!(matches!(
        round_trip(&DialogueCodec, &cx, &base, &relined),
        RoundTrip::Exact(m) if m["lines"] == json!(["Hi."])
    ));

    let mut speaker = base.clone();
    speaker["speaker"] = json!("other");
    assert_eq!(
        round_trip(&DialogueCodec, &cx, &base, &speaker),
        RoundTrip::Declined
    );
}

fn palette(id: &str, modes: &Value, extra: &[(&str, &str)]) -> MemorySource {
    let body = json!({"palette": modes}).to_string();
    let mut files = vec![("patches/maps/village.json", body.as_str())];
    files.extend_from_slice(extra);
    overlay(id, &json!({}), &files)
}

#[test]
fn palette_shorthand_checks_asset_layers_and_round_trips() {
    let live = json!({"maps/village.png": "live"});
    let (result, mut sources) = run(vec![palette("glow", &live, &[])]);
    let mut content = result.expect("loads");
    content
        .doc("maps/village.json", &mut sources)
        .expect("composes");
    assert_eq!(
        file_value(content.value("maps/village.json"))["art_redirects"],
        json!({"maps/village.png": "maps/village.index.png"})
    );

    let stale: PaletteError = shorthand_error(vec![palette(
        "stale",
        &live,
        &[("assets/maps/village.png", "new art")],
    )]);
    assert!(
        matches!(stale, PaletteError::StaleIndex { .. }),
        "{stale:?}"
    );
    let (result, _) = run_with(
        "base",
        vec![palette(
            "fresh",
            &live,
            &[
                ("assets/maps/village.png", "new art"),
                ("assets/maps/village.index.png", "new index"),
            ],
        )],
        true,
    );
    result.expect("art and index from the same layer are consistent");

    let missing: PaletteError = shorthand_error(vec![palette(
        "lost",
        &json!({"maps/field.png": "live"}),
        &[],
    )]);
    assert_eq!(
        missing,
        PaletteError::MissingIndex {
            index: "maps/field.index.png".into()
        }
    );
    let odd: PaletteError =
        shorthand_error(vec![palette("odd", &json!({"art/x.png": "live"}), &[])]);
    assert!(matches!(odd, PaletteError::NotMapArt { .. }));

    let assets = BTreeMap::from([
        (RelPath::parse("maps/cave.png").unwrap(), 0),
        (RelPath::parse("maps/cave.index.png").unwrap(), 0),
    ]);
    let cx = cx("maps/cave.json", &assets);
    let base = json!({"name": "cave", "music": 9, "tiles": [[0]],
        "art_redirects": {"maps/cave.png": "maps/cave.index.png"}});
    let mut baked = base.clone();
    baked["art_redirects"] = json!({});
    assert!(matches!(
        round_trip(&PaletteCodec, &cx, &base, &baked),
        RoundTrip::Exact(m) if m["palette"] == json!({"maps/cave.png": "baked"})
    ));
    assert!(matches!(
        round_trip(&PaletteCodec, &cx, &baked, &base),
        RoundTrip::Exact(m) if m["palette"] == json!({"maps/cave.png": "live"})
    ));
}

#[test]
fn the_build_manifest_is_read_only_except_its_title() {
    let sha = patch(
        "forge",
        "patches/manifest.json",
        &json!({"source_digest": "f".repeat(40)}),
    );
    assert_eq!(
        patch_kind(vec![sha]),
        PatchErrorKind::ReadOnlyField("source_digest".into())
    );
    let title = patch(
        "retitle",
        "patches/manifest.json",
        &json!({"title": "Remix"}),
    );
    let (result, _) = run(vec![title]);
    let build = file_value(result.expect("loads").value("build"));
    assert_eq!(build["title"], "Remix");
    assert_eq!(build["source_digest"], SHA);
}

#[test]
fn art_only_packs_keep_vanilla_saves_and_data_changes_isolate_them() {
    let art = overlay(
        "hd-art",
        &json!({}),
        &[
            ("assets/maps/village.png", "hd"),
            ("assets/sprites/hero.png", "hd"),
        ],
    );
    let (result, _) = run(vec![art]);
    let plan = save_plan(&result.expect("loads"), &PRESENTATION);
    assert_eq!(plan.scope, SaveScope::Vanilla);
    assert_eq!(plan.art_only.len(), 1);

    let art = overlay("hd-art", &json!({}), &[("assets/maps/village.png", "hd")]);
    let data = patch(
        "cheap",
        "patches/data/items.json",
        &json!({"0": {"price": 1}}),
    );
    let extra = overlay("story", &json!({}), &[("scripts/intro.txt", "text")]);
    let (result, _) = run(vec![art, data, extra]);
    let plan = save_plan(&result.expect("loads"), &PRESENTATION);
    assert_eq!(
        plan.scope,
        SaveScope::Profile {
            slug: "cheap+story".into()
        }
    );
    assert_eq!(
        plan.affecting[0].1,
        [SaveCause::Patch {
            target: RelPath::parse("data/items.json").unwrap()
        }]
    );
    assert!(matches!(plan.affecting[1].1[..], [SaveCause::Extra { .. }]));

    let start = overlay(
        "new-start",
        &json!({"game": {"cartridge": {"start_map": "cave"}}}),
        &[("assets/maps/cave.png", "x")],
    );
    let (result, _) = run(vec![start]);
    let plan = save_plan(&result.expect("loads"), &PRESENTATION);
    assert_eq!(plan.affecting[0].1, [SaveCause::GameExtension]);

    let (result, _) = run_with("sandbox", Vec::new(), false);
    let plan = save_plan(&result.expect("loads"), &PRESENTATION);
    assert_eq!(
        plan.affecting[0].1,
        [SaveCause::Root {
            kind: PackKind::Sandbox
        }]
    );
}

#[test]
fn sharing_refuses_root_copies_always_and_derived_content_without_the_opt_in() {
    let mut sources = SourceMap::new();
    let spec = content_spec();
    let root = open::<CartridgeExt>(root_files("base"), &mut sources);
    let mut root_content =
        load(&spec, &[&root], &LoadOptions::default(), &mut sources).expect("root loads");

    let copy = open::<CartridgeExt>(
        overlay("copy", &json!({}), &[("assets/maps/cave.png", "cave art")]),
        &mut sources,
    );
    let refused = ensure_shareable(
        &spec,
        &copy,
        &root,
        &mut root_content,
        Derived::Allow,
        &mut sources,
    );
    assert!(matches!(
        refused,
        Err(ShareError::Refused { ref notices, .. })
            if matches!(notices[..], [ShareNotice::IdenticalRootAsset { .. }])
    ));

    let whole = json!({"0": {"parts": [{"text": "Hi."}]}}).to_string();
    let derived = open::<CartridgeExt>(
        overlay(
            "rewrite",
            &json!({}),
            &[
                ("patches/data/dialogue.json", &whole),
                ("assets/maps/cave.png", "redrawn"),
            ],
        ),
        &mut sources,
    );
    let Err(ShareError::Refused { notices, errors }) = ensure_shareable(
        &spec,
        &derived,
        &root,
        &mut root_content,
        Derived::Refuse,
        &mut sources,
    ) else {
        panic!("derived content refused by default")
    };
    assert_eq!(notices.len(), 2, "{notices:?}");
    assert!(
        errors
            .iter()
            .all(|e| matches!(*e.kind, KitPackErrorKind::DerivedContent { .. }))
    );
    let notes = ensure_shareable(
        &spec,
        &derived,
        &root,
        &mut root_content,
        Derived::Allow,
        &mut sources,
    )
    .expect("the author attests the derived content");
    assert_eq!(notes.len(), 2);

    let base = open::<CartridgeExt>(root_files("base"), &mut sources);
    assert!(matches!(
        ensure_shareable(
            &spec,
            &base,
            &root,
            &mut root_content,
            Derived::Allow,
            &mut sources
        ),
        Err(ShareError::BaseKind { .. })
    ));
}

#[test]
fn exporting_dialogue_and_palette_edits_via_diff_doc_emits_shareable_shorthands() {
    let mut sources = SourceMap::new();
    let spec = content_spec();
    let root = open::<CartridgeExt>(root_files("base"), &mut sources);
    let mut root_content =
        load(&spec, &[&root], &LoadOptions::default(), &mut sources).expect("root loads");

    let base_dlg = root_content
        .doc("dialogue", &mut sources)
        .expect("dialogue")
        .clone();
    let mut edited_dlg_val =
        match kit_pack::compose::encode_doc(&spec.pack().docs["dialogue"], &base_dlg) {
            DocWire::File(v) => v,
            DocWire::Dir(_) => panic!(),
        };
    // Row 0 changes both `speaker` and a control-coded line -> should emit `speaker` + `replace` (`DialogueCodec`).
    edited_dlg_val[0]["speaker"] = json!("mayor");
    edited_dlg_val[0]["parts"][3]["text"] = json!("Stay a spell.");
    edited_dlg_val[0]["screens"][0]["lines"][1] = json!("Stay a spell.");
    edited_dlg_val[0]["text"] = json!("Welcome to the village.\nStay a spell.");
    let edited_dlg = decode_doc(
        &spec.pack().docs["dialogue"],
        &DocWire::File(edited_dlg_val.clone()),
    )
    .unwrap();
    let DocWire::File(dlg_patch) = spec
        .diff_doc(
            "dialogue",
            &base_dlg,
            &edited_dlg,
            &BTreeSet::new(),
            1,
            &BTreeMap::new(),
        )
        .unwrap()
        .unwrap()
    else {
        panic!();
    };
    assert_eq!(
        dlg_patch["0"],
        json!({"speaker": "mayor", "replace": [["Rest a while", "Stay a spell"]]})
    );

    // Map edit using the root index asset -> `PaletteCodec` emits `palette`.
    let base_map = root_content
        .doc("maps/village.json", &mut sources)
        .expect("village map")
        .clone();
    let mut edited_map_val =
        match kit_pack::compose::encode_doc(&spec.pack().docs["maps"], &base_map) {
            DocWire::File(v) => v,
            DocWire::Dir(_) => panic!(),
        };
    edited_map_val["art_redirects"] = json!({"maps/village.png": "maps/village.index.png"});
    let edited_map = decode_doc(
        &spec.pack().docs["maps"],
        &DocWire::File(edited_map_val.clone()),
    )
    .unwrap();
    let assets = BTreeMap::from([
        (RelPath::parse("maps/village.png").unwrap(), 0usize),
        (RelPath::parse("maps/village.index.png").unwrap(), 0usize),
    ]);
    let DocWire::File(map_patch) = spec
        .diff_doc(
            "maps/village.json",
            &base_map,
            &edited_map,
            &BTreeSet::new(),
            1,
            &assets,
        )
        .unwrap()
        .unwrap()
    else {
        panic!();
    };
    assert_eq!(map_patch, json!({"palette": {"maps/village.png": "live"}}));

    let exported = open::<CartridgeExt>(
        overlay(
            "exported",
            &json!({}),
            &[
                ("patches/data/dialogue.json", &dlg_patch.to_string()),
                ("patches/maps/village.json", &map_patch.to_string()),
            ],
        ),
        &mut sources,
    );
    let mut reloaded = load(
        &spec,
        &[&root, &exported],
        &LoadOptions::default(),
        &mut sources,
    )
    .expect("reloads");
    assert_eq!(reloaded.doc("dialogue", &mut sources).unwrap(), &edited_dlg);
    assert_eq!(
        reloaded.doc("maps/village.json", &mut sources).unwrap(),
        &edited_map
    );
    let notes = ensure_shareable(
        &spec,
        &exported,
        &root,
        &mut root_content,
        Derived::Refuse,
        &mut sources,
    )
    .expect("dialogue + palette shorthand export is strictly shareable");
    assert!(notes.is_empty(), "{notes:?}");
}
