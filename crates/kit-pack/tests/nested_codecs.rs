//! Shorthand codecs at nested sites (a table inside the rows of another,
//! in eager, lazy and merged-directory documents) and in rows added under
//! `$add`: expansion, provenance, and every refusal located at the member
//! the author wrote.

mod quests;
mod support;

use kit_diag::SourceMap;
use kit_pack::compose::DocWire;
use kit_pack::content::{ContentSpec, ContentSpecError, Site, SiteStep};
use kit_pack::error::{Expected, PatchErrorKind, Seg};
use kit_pack::key::{Key, KeyTy};
use kit_pack::loader::{Content, LoadOptions, check, load};
use kit_pack::num::FloatPolicy;
use kit_pack::report::{KitPackError, KitPackErrorKind, Report};
use kit_pack::source::MemorySource;
use kit_pack::ty::{
    DocSpec, Encoding, Extras, FieldDef, Layout, Order, PackSpec, Rows, SlotClass, StructTy,
    TableSpec, Ty,
};
use quests::*;
use serde_json::{Value, json};
use std::collections::BTreeMap;
use support::{open, overlay};

fn mount(overlays: Vec<MemorySource>) -> (Result<Content, Report>, SourceMap) {
    let mut sources = SourceMap::new();
    let mut packs = vec![open(root_source(), &mut sources)];
    for o in overlays {
        packs.push(open(o, &mut sources));
    }
    let refs: Vec<_> = packs.iter().collect();
    let result = load(
        &content_spec(),
        &refs,
        &LoadOptions::default(),
        &mut sources,
    );
    (result, sources)
}

fn checked(overlays: Vec<MemorySource>) -> (Report, SourceMap) {
    let mut sources = SourceMap::new();
    let mut packs = vec![open(root_source(), &mut sources)];
    for o in overlays {
        packs.push(open(o, &mut sources));
    }
    let refs: Vec<_> = packs.iter().collect();
    let report = check(
        &content_spec(),
        &refs,
        &LoadOptions::default(),
        &mut sources,
    );
    (report, sources)
}

fn quest_patch(id: &str, body: &str) -> MemorySource {
    overlay(id, json!({}), &[("patches/data/quests.json", body)])
}

fn quests(content: &Content) -> Value {
    match content.value("quests") {
        Some(DocWire::File(v)) => v,
        other => panic!("one-file document: {other:?}"),
    }
}

/// The only error of `report`.
fn only(report: &Report) -> &KitPackError {
    let [error] = report.errors.as_slice() else {
        panic!("one error: {report}")
    };
    error
}

/// The only error of a load of `body` as a patch of the quest book.
fn refusal(body: &str) -> (KitPackError, String) {
    let (result, sources) = mount(vec![quest_patch("bad", body)]);
    let report = result.expect_err(body);
    let error = only(&report).clone();
    (error, report.render(&sources))
}

fn key_str(s: &str) -> Seg {
    Seg::Key(Key::str(s))
}

fn field(f: &str) -> Seg {
    Seg::Field(f.into())
}

fn entry_path(entry: &str) -> Vec<Seg> {
    vec![
        Seg::Doc("quests".into()),
        field("trees"),
        Seg::Key(Key::int(1)),
        field("entries"),
        key_str(entry),
    ]
}

#[test]
fn a_nested_site_must_lead_to_a_table_of_struct_rows() {
    let bad = |site: Site| {
        plain_builder()
            .codec(site, Fixed(&["say"], &["text"]))
            .build()
            .unwrap_err()
    };
    for (doc, steps) in [
        ("nowhere", "trees/*/entries"),
        ("quests", "trees/*/nope"),
        ("quests", "trees/entries"),
        ("quests", "*/trees"),
        ("quests", "trees/*/label"),
        ("quests", "trees/*/entries/*"),
        ("quests", "title"),
    ] {
        let error = bad(nested(doc, steps));
        assert_eq!(
            error,
            ContentSpecError::BadSite(format!("{doc}:{steps}")),
            "{doc}:{steps}"
        );
    }
    assert_eq!(
        bad(Site::NestedRows {
            doc: "quests".into(),
            path: Vec::new(),
        }),
        ContentSpecError::BadSite("quests:".into())
    );
    let key_clash = plain_builder()
        .codec(
            nested("quests", "trees/*/entries"),
            Fixed(&["speaker"], &[]),
        )
        .build()
        .unwrap_err();
    assert_eq!(key_clash, ContentSpecError::CodecKeyIsField("speaker"));
    let unknown = plain_builder()
        .codec(
            nested("quests", "trees/*/steps"),
            Fixed(&["say"], &["face"]),
        )
        .build()
        .unwrap_err();
    assert_eq!(unknown, ContentSpecError::CodecWritesUnknown("face"));
    for steps in ["trees/*/entries", "trees/*/steps", "trees"] {
        plain_builder()
            .codec(nested("quests", steps), Fixed(&["say"], &[]))
            .build()
            .unwrap_or_else(|e| panic!("{steps}: {e}"));
    }
}

#[test]
fn a_nested_site_does_not_step_through_slot_keyed_rows() {
    let slots = Ty::Table(Box::new(TableSpec {
        name: None,
        key: KeyTy::int(1),
        encoding: Encoding::KeyedArray {
            key_fields: Vec::new(),
            order: Order::Dense,
        },
        rows: Rows::BySlot(vec![SlotClass {
            first: 0,
            last: 1,
            row: Ty::Struct(StructTy::of(vec![(
                "lines",
                FieldDef::req(Ty::Table(Box::new(TableSpec {
                    name: None,
                    key: KeyTy::str(4),
                    encoding: Encoding::MapObject,
                    rows: Rows::Uniform(Ty::Struct(StructTy::of(vec![(
                        "text",
                        FieldDef::req(str_ty(8)),
                    )]))),
                    add: true,
                    delete: true,
                    min_rows: 0,
                    max_rows: None,
                }))),
            )])),
        }]),
        add: false,
        delete: false,
        min_rows: 2,
        max_rows: Some(2),
    }));
    let pack = PackSpec {
        docs: BTreeMap::from([(
            "slots".into(),
            DocSpec {
                root: slots,
                floats: FloatPolicy::Disallow,
                layout: Layout::File,
                extras: Extras::Refuse,
            },
        )]),
        budgets: Vec::new(),
    };
    let error = ContentSpec::builder(pack)
        .file("slots", "slots.json")
        .codec(nested("slots", "*/lines"), Fixed(&["say"], &["text"]))
        .build()
        .unwrap_err();
    assert_eq!(error, ContentSpecError::BadSite("slots:*/lines".into()));
}

#[test]
fn codecs_on_the_same_records_may_not_share_a_key() {
    let twice = plain_builder()
        .codec(nested("quests", "trees/*/entries"), Say)
        .codec(
            nested("quests", "trees/*/entries"),
            Fixed(&["mood", "say"], &[]),
        )
        .build()
        .unwrap_err();
    assert_eq!(twice, ContentSpecError::OverlappingCodecKeys("say"));
    // The same key at different sites reads different records.
    plain_builder()
        .codec(nested("quests", "trees/*/entries"), Say)
        .codec(nested("quests", "trees/*/steps"), Say)
        .codec(nested("rooms", "notes"), Say)
        .build()
        .expect("distinct sites");
}

#[test]
fn a_named_table_site_and_its_nested_spelling_are_the_same_records() {
    let mut pack = pack_spec();
    let Some(DocSpec {
        root: Ty::Table(scenes),
        ..
    }) = pack.docs.get_mut("scenes")
    else {
        panic!("scenes is a table")
    };
    scenes.name = Some("scenes".into());
    let error = ContentSpec::builder(pack)
        .file("quests", "data/quests.json")
        .each_file("rooms", "rooms", "json")
        .merged_dir("scenes", "data/scenes", "json")
        .codec(Site::Rows("scenes".into()), Fixed(&["say"], &[]))
        .codec(
            Site::NestedRows {
                doc: "scenes".into(),
                path: Vec::<SiteStep>::new(),
            },
            Fixed(&["say"], &[]),
        )
        .build()
        .unwrap_err();
    assert_eq!(error, ContentSpecError::OverlappingCodecKeys("say"));
}

#[test]
fn a_nested_shorthand_expands_into_ordinary_writes_with_provenance() {
    let voices = quest_patch(
        "voices",
        r#"{"trees": {"1": {
            "entries": {"greet": {"say": "Who|goes", "mood": "grim"}},
            "steps": {"1": {"say": "Run|Hide"}}
        }}}"#,
    );
    let (result, _) = mount(vec![voices]);
    let content = result.expect("loads");
    let book = quests(&content);
    assert_eq!(
        book["trees"][0]["entries"]["greet"],
        json!({"speaker": "guard", "text": ["Who", "goes"], "face": 2})
    );
    assert_eq!(
        book["trees"][0]["steps"][0],
        json!({"id": 1, "cue": "start", "text": ["Run", "Hide"]})
    );
    let ledger = content.ledger().expect("provenance on");
    let mut text = entry_path("greet");
    text.push(field("text"));
    let writer = ledger.last_writer(&text).and_then(|w| content.writer(w));
    assert_eq!(writer.map(|p| p.as_str()), Some("voices"));
}

#[test]
fn nested_shorthand_failures_are_located_where_the_author_wrote_them() {
    let (error, rendered) = refusal(
        "{\"trees\": {\"1\": {\"entries\": {\"greet\": {\n  \"say\": \"a\",\n  \"text\": [\"b\"]\n}}}}}",
    );
    assert!(matches!(
        &*error.kind,
        KitPackErrorKind::ShorthandConflict { codec: "say", field } if field == "text"
    ));
    assert_eq!(error.pointer(), "/trees/1/entries/greet/text");
    assert_eq!(error.pack.as_ref().map(|p| p.as_str()), Some("bad"));
    assert!(
        rendered.contains("bad/patches/data/quests.json:3:11"),
        "{rendered}"
    );
    let (error, _) = refusal(r#"{"trees": {"1": {"entries": {"greet": {"say": ""}}}}}"#);
    let KitPackErrorKind::Shorthand(e) = &*error.kind else {
        panic!("codec error: {error:?}")
    };
    assert_eq!(e.downcast_ref::<SayError>(), Some(&SayError::NotLines));
    assert_eq!(error.pointer(), "/trees/1/entries/greet/say");
    let (error, _) = refusal(r#"{"trees": {"1": {"steps": {"1": {"say": 7}}}}}"#);
    assert!(matches!(&*error.kind, KitPackErrorKind::Shorthand(_)));
    assert_eq!(error.pointer(), "/trees/1/steps/1/say");
}

#[test]
fn a_shorthand_under_a_row_the_base_lacks_is_an_unknown_key() {
    for (body, pointer) in [
        (
            r#"{"trees": {"9": {"entries": {"greet": {"say": "x"}}}}}"#,
            "/trees/9",
        ),
        (
            r#"{"trees": {"9": {"entries": {"$add": {"new": {"speaker": "a", "say": "x"}}}}}}"#,
            "/trees/9",
        ),
        (
            r#"{"trees": {"1": {"entries": {"nope": {"say": "x"}}}}}"#,
            "/trees/1/entries/nope",
        ),
        // Without a shorthand the engine's apply finds the same thing.
        (
            r#"{"trees": {"9": {"entries": {"greet": {"speaker": "x"}}}}}"#,
            "/trees/9",
        ),
    ] {
        let (error, _) = refusal(body);
        assert!(
            matches!(
                &*error.kind,
                KitPackErrorKind::Patch(PatchErrorKind::UnknownKey)
            ),
            "{body}: {error:?}"
        );
        assert_eq!(error.pointer(), pointer, "{body}");
    }
}

#[test]
fn a_shorthand_inside_an_enclosing_complete_value_has_no_base() {
    for (body, codec, pointer) in [
        (
            r#"{"trees": {"$add": {"5": {"label": "x", "steps": [],
                "entries": {"e": {"speaker": "a", "say": "b"}}}}}}"#,
            "say",
            "/trees/$add/5/entries/e/say",
        ),
        (
            r#"{"trees": {"1": {"$replace": {"label": "x", "steps": [],
                "entries": {"e": {"speaker": "a", "mood": "calm", "text": []}}}}}}"#,
            "mood",
            "/trees/1/$replace/entries/e/mood",
        ),
        (
            r#"{"trees": {"$replace": [{"id": 3, "label": "x", "entries": {},
                "steps": [{"id": 1, "cue": "c", "say": "b"}]}]}}"#,
            "say",
            "/trees/$replace/0/steps/0/say",
        ),
        (
            r#"{"trees": {"1": {"entries": {"$replace": {"e": {"speaker": "a", "say": "b"}}}}}}"#,
            "say",
            "/trees/1/entries/$replace/e/say",
        ),
        (
            r#"{"trees": {"1": {"steps": {"$replace": [{"id": 4, "cue": "c", "say": "b"}]}}}}"#,
            "say",
            "/trees/1/steps/$replace/0/say",
        ),
        (
            r#"{"trees": {"1": {"entries": {"greet": {"$replace": {"speaker": "a", "say": "b"}}}}}}"#,
            "say",
            "/trees/1/entries/greet/$replace/say",
        ),
        (
            r#"{"$replace": {"title": "t", "trees": [{"id": 1, "label": "x", "steps": [],
                "entries": {"e": {"speaker": "a", "shout": "b"}}}]}}"#,
            "shout",
            "/$replace/trees/0/entries/e/shout",
        ),
    ] {
        let (error, _) = refusal(body);
        assert!(
            matches!(&*error.kind, KitPackErrorKind::ShorthandWithoutBase { codec: c } if *c == codec),
            "{body}: {error:?}"
        );
        assert_eq!(error.pointer(), pointer, "{body}");
    }
}

#[test]
fn an_added_row_expands_a_shorthand_its_codec_offers() {
    let adds = quest_patch(
        "adds",
        r#"{"trees": {"1": {
            "entries": {"$add": {"bye": {"speaker": "cook", "say": "See|you", "mood": "glad"}}},
            "steps": {"$add": {"2": {"cue": "end", "say": "Done"}}}
        }}}"#,
    );
    let (result, _) = mount(vec![adds]);
    let content = result.expect("loads");
    let book = quests(&content);
    assert_eq!(
        book["trees"][0]["entries"]["bye"],
        json!({"speaker": "cook", "text": ["See", "you"], "face": 1})
    );
    assert_eq!(
        book["trees"][0]["steps"][1],
        json!({"id": 2, "cue": "end", "text": ["Done"]})
    );
    let ledger = content.ledger().expect("provenance on");
    let writer = ledger
        .last_writer(&entry_path("bye"))
        .and_then(|w| content.writer(w));
    assert_eq!(writer.map(|p| p.as_str()), Some("adds"));
}

#[test]
fn an_added_row_shorthand_is_refused_when_its_codec_cannot_add() {
    let (error, _) = refusal(
        r#"{"trees": {"1": {"entries": {"$add": {"bye": {"speaker": "cook", "shout": "hey"}}}}}}"#,
    );
    assert!(matches!(
        &*error.kind,
        KitPackErrorKind::ShorthandWithoutBase { codec: "shout" }
    ));
    assert_eq!(error.pointer(), "/trees/1/entries/$add/bye/shout");
}

#[test]
fn an_added_row_shorthand_beside_a_plain_written_field_conflicts() {
    let (error, _) = refusal(
        r#"{"trees": {"1": {"entries": {"$add": {"bye": {"speaker": "cook", "say": "a", "text": ["b"]}}}}}}"#,
    );
    assert!(matches!(
        &*error.kind,
        KitPackErrorKind::ShorthandConflict { codec: "say", field } if field == "text"
    ));
    assert_eq!(error.pointer(), "/trees/1/entries/$add/bye/text");
    // A second codec's expansion is plain to the codec after it.
    let (error, _) = refusal(
        r#"{"trees": {"1": {"entries": {"$add": {"bye": {"speaker": "cook", "mood": "glad", "face": 3}}}}}}"#,
    );
    assert!(matches!(
        &*error.kind,
        KitPackErrorKind::ShorthandConflict { codec: "mood", field } if field == "face"
    ));
}

#[test]
fn an_added_row_expansion_may_only_change_its_codecs_fields() {
    for (say, plain, outside) in [
        ("!speaker", json!({}), "speaker"),
        ("!drop", json!({"face": 3}), "face"),
        ("!invent", json!({}), "face"),
    ] {
        let mut row = json!({"speaker": "cook", "say": say});
        if let (Some(r), Value::Object(p)) = (row.as_object_mut(), plain) {
            r.extend(p);
        }
        let body = json!({"trees": {"1": {"entries": {"$add": {"bye": row}}}}}).to_string();
        let (error, _) = refusal(&body);
        assert!(
            matches!(
                &*error.kind,
                KitPackErrorKind::ShorthandOutsideWrites { codec: "say", field } if field == outside
            ),
            "{say}: {error:?}"
        );
        assert_eq!(error.pointer(), "/trees/1/entries/$add/bye/say", "{say}");
    }
}

#[test]
fn an_added_row_is_decoded_like_any_added_row() {
    let add = |row: Value| json!({"trees": {"1": {"entries": {"$add": {"bye": row}}}}}).to_string();
    // What the codec wrote is blamed on its shorthand.
    let (error, _) = refusal(&add(json!({"speaker": "cook", "say": "!long"})));
    assert!(
        matches!(
            &*error.kind,
            KitPackErrorKind::Patch(PatchErrorKind::TooManyItems)
        ),
        "{error:?}"
    );
    assert_eq!(error.pointer(), "/trees/1/entries/$add/bye/say");
    let (error, _) = refusal(&add(json!({"speaker": "cook", "say": "!scalar"})));
    assert!(matches!(
        &*error.kind,
        KitPackErrorKind::Patch(PatchErrorKind::WrongType(_))
    ));
    assert_eq!(error.pointer(), "/trees/1/entries/$add/bye/say");
    // What the author wrote is the engine's to locate.
    let (error, _) = refusal(&add(json!({"speaker": 5, "say": "Hi"})));
    assert!(matches!(
        &*error.kind,
        KitPackErrorKind::Patch(PatchErrorKind::WrongType(_))
    ));
    assert_eq!(error.pointer(), "/trees/1/entries/$add/bye/speaker");
    let (error, _) = refusal(&add(json!({"say": "Hi"})));
    assert!(
        matches!(&*error.kind, KitPackErrorKind::Patch(PatchErrorKind::MissingField(f)) if f == "speaker"),
        "{error:?}"
    );
    assert_eq!(error.pointer(), "/trees/1/entries/$add/bye");
    // An empty `$add` is still the engine's error, not dropped.
    let (error, _) = refusal(r#"{"trees": {"1": {"entries": {"$add": {}}}}}"#);
    assert!(matches!(
        &*error.kind,
        KitPackErrorKind::Patch(PatchErrorKind::EmptyDirective("$add"))
    ));
}

fn room_patch(id: &str, body: &str) -> MemorySource {
    overlay(id, json!({}), &[("patches/rooms/hall.json", body)])
}

#[test]
fn lazy_nested_sites_are_shape_checked_at_mount_and_expanded_on_request() {
    let notes = room_patch(
        "notes",
        r#"{"notes": {"sign": {"say": "Open|now"}, "$add": {"exit": {"speaker": "arrow", "say": "Out"}}}}"#,
    );
    let (result, mut sources) = mount(vec![notes]);
    let mut content = result.expect("mounts: shorthand waits for the base");
    assert!(content.value("rooms/hall.json").is_none(), "lazy");
    content
        .doc("rooms/hall.json", &mut sources)
        .expect("composes");
    let Some(DocWire::File(hall)) = content.value("rooms/hall.json") else {
        panic!("composed")
    };
    assert_eq!(
        hall["notes"],
        json!({
            "sign": {"speaker": "board", "text": ["Open", "now"]},
            "exit": {"speaker": "arrow", "text": ["Out"]}
        })
    );
    let (report, _) = checked(vec![room_patch(
        "notes",
        r#"{"notes": {"$add": {"exit": {"speaker": "arrow", "say": "Out"}}}}"#,
    )]);
    assert!(report.errors.is_empty(), "{report}");
}

#[test]
fn a_lazy_document_refuses_at_mount_what_needs_no_base() {
    for (body, pointer) in [
        (
            r#"{"notes": {"$replace": {"sign": {"speaker": "x", "say": "y"}}}}"#,
            "/notes/$replace/sign/say",
        ),
        (
            r#"{"notes": {"sign": {"say": "x", "speaker": 5}}}"#,
            "/notes/sign/speaker",
        ),
        (r#"{"notes": {"$add": {}}}"#, "/notes/$add"),
    ] {
        let (result, _) = mount(vec![room_patch("bad", body)]);
        let report = result.expect_err(body);
        assert_eq!(only(&report).pointer(), pointer, "{body}: {report}");
    }
    // What needs the base waits for the document's composition.
    let late = r#"{"notes": {"sign": {"say": ""}, "$add": {"exit": {"say": "Out"}}}}"#;
    let (result, mut sources) = mount(vec![room_patch("late", late)]);
    let mut content = result.expect("mounts");
    let report = content.doc("rooms/hall.json", &mut sources).unwrap_err();
    assert!(
        matches!(&*only(&report).kind, KitPackErrorKind::Shorthand(_)),
        "{report}"
    );
    let (report, _) = checked(vec![room_patch("late", late)]);
    assert_eq!(report.errors.len(), 1, "{report}");
}

#[test]
fn a_mod_added_member_cannot_use_a_nested_shorthand() {
    let attic = overlay(
        "attic",
        json!({}),
        &[(
            "patches/rooms/attic.json",
            r#"{"name": "attic", "notes": {"n": {"speaker": "x", "say": "y"}}}"#,
        )],
    );
    let (result, _) = mount(vec![attic]);
    let report = result.expect_err("refused");
    let error = only(&report);
    assert!(matches!(
        &*error.kind,
        KitPackErrorKind::ShorthandWithoutBase { codec: "say" }
    ));
    assert_eq!(error.pointer(), "/notes/n/say");
}

#[test]
fn merged_directory_rows_reach_nested_sites() {
    let chirp = overlay(
        "chirp",
        json!({}),
        &[(
            "patches/data/scenes/one.json",
            r#"{"dawn": {"cues": {"a": {"say": "Chirp|chirp"}}}}"#,
        )],
    );
    let (result, _) = mount(vec![chirp]);
    let content = result.expect("loads");
    let Some(DocWire::Dir(files)) = content.value("scenes") else {
        panic!("merged directory")
    };
    assert_eq!(
        files["one.json"]["dawn"]["cues"]["a"]["text"],
        json!(["Chirp", "chirp"])
    );
    let clash = overlay(
        "clash",
        json!({}),
        &[(
            "patches/data/scenes/one.json",
            "{\"dawn\": {\"cues\": {\"a\": {\"say\": \"x\", \"text\": []}}}}",
        )],
    );
    let (result, sources) = mount(vec![clash]);
    let report = result.expect_err("conflict");
    assert_eq!(only(&report).pointer(), "/dawn/cues/a/text");
    let rendered = report.render(&sources);
    assert!(
        rendered.contains("clash/patches/data/scenes/one.json:1:46"),
        "{rendered}"
    );
}

#[test]
fn a_later_layer_edits_a_row_an_earlier_layer_added_with_a_shorthand() {
    let first = quest_patch(
        "first",
        r#"{"trees": {"1": {"entries": {"$add": {"bye": {"speaker": "cook", "say": "See"}}}}}}"#,
    );
    let second = overlay(
        "second",
        json!({"load_after": ["first"]}),
        &[(
            "patches/data/quests.json",
            r#"{"trees": {"1": {"entries": {"bye": {"say": "Later|then"}}}}}"#,
        )],
    );
    let (result, _) = mount(vec![first, second]);
    let content = result.expect("loads");
    assert_eq!(
        quests(&content)["trees"][0]["entries"]["bye"]["text"],
        json!(["Later", "then"])
    );
    let ledger = content.ledger().expect("provenance on");
    let mut text = entry_path("bye");
    text.push(field("text"));
    let writer = ledger.last_writer(&text).and_then(|w| content.writer(w));
    assert_eq!(writer.map(|p| p.as_str()), Some("second"));
    let wrong = overlay(
        "wrong",
        json!({"load_after": ["first"]}),
        &[(
            "patches/data/quests.json",
            r#"{"trees": {"1": {"entries": {"bye": {"say": "x", "text": []}}}}}"#,
        )],
    );
    let first = quest_patch(
        "first",
        r#"{"trees": {"1": {"entries": {"$add": {"bye": {"speaker": "cook", "say": "See"}}}}}}"#,
    );
    let (result, _) = mount(vec![first, wrong]);
    let report = result.expect_err("conflict in the second layer");
    let error = only(&report);
    assert_eq!(error.pack.as_ref().map(|p| p.as_str()), Some("wrong"));
    assert_eq!(error.pointer(), "/trees/1/entries/bye/text");
}

/// A spec with an optional nullable struct holding a map table, plus
/// nullable tables and nullable rows, in eager or lazy mode.
fn nullable_spec(lazy: bool) -> ContentSpec {
    use kit_pack::key::KeyTy;
    use kit_pack::num::FloatPolicy;
    use kit_pack::ty::{
        DocSpec, Encoding, Extras, FieldDef, Layout, PackSpec, Rows, StructTy, TableSpec, Ty,
    };
    use quests::{SayEntry, str_ty};
    use std::collections::BTreeMap;

    let entry = || {
        Ty::Struct(StructTy::of(vec![
            ("speaker", FieldDef::req(str_ty(16))),
            (
                "text",
                FieldDef::req(Ty::List {
                    item: Box::new(str_ty(40)),
                    max_items: 4,
                }),
            ),
            ("face", FieldDef::opt(Ty::Int { min: 0, max: 9 })),
        ]))
    };
    let table = |row: Ty| {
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
    };
    let sys_struct = || {
        Ty::Struct(StructTy::of(vec![(
            "messages",
            FieldDef::req(table(entry())),
        )]))
    };
    let group_struct = Ty::Struct(StructTy::of(vec![(
        "entries",
        FieldDef::req(table(entry())),
    )]));
    let root = Ty::Struct(StructTy::of(vec![
        ("title", FieldDef::req(str_ty(16))),
        (
            "system_messages",
            FieldDef::opt(Ty::Nullable(Box::new(sys_struct()))),
        ),
        ("plain_opt", FieldDef::opt(sys_struct())),
        (
            "groups",
            FieldDef::opt(Ty::Nullable(Box::new(table(group_struct)))),
        ),
        (
            "opt_table",
            FieldDef::opt(Ty::Nullable(Box::new(table(entry())))),
        ),
        (
            "opt_rows",
            FieldDef::opt(table(Ty::Nullable(Box::new(entry())))),
        ),
    ]));
    let pack = PackSpec {
        docs: BTreeMap::from([(
            "dialogue".into(),
            DocSpec {
                root,
                floats: FloatPolicy::Disallow,
                layout: Layout::File,
                extras: Extras::Refuse,
            },
        )]),
        budgets: Vec::new(),
    };
    let mut builder = ContentSpec::builder(pack)
        .file("dialogue", "data/dialogue.json")
        .codec(
            quests::nested("dialogue", "system_messages/messages"),
            SayEntry,
        )
        .codec(quests::nested("dialogue", "plain_opt/messages"), SayEntry)
        .codec(quests::nested("dialogue", "groups/*/entries"), SayEntry)
        .codec(quests::nested("dialogue", "opt_table"), SayEntry)
        .codec(quests::nested("dialogue", "opt_rows"), SayEntry);
    if lazy {
        builder = builder.lazy("dialogue");
    }
    builder.build().expect("valid nullable spec")
}

fn load_nullable(
    spec: &ContentSpec,
    base_json: &str,
    patches: &[(&str, Value, &str)],
) -> Result<Value, kit_pack::report::Report> {
    let mut sources = SourceMap::new();
    let root = open(
        MemorySource::new("root")
            .with("mod.json", support::manifest("base", "base", json!({})))
            .with("data/dialogue.json", base_json),
        &mut sources,
    );
    let mods: Vec<_> = patches
        .iter()
        .map(|(id, rel, body)| {
            open(
                overlay(id, rel.clone(), &[("patches/data/dialogue.json", body)]),
                &mut sources,
            )
        })
        .collect();
    let mut layers: Vec<_> = vec![&root];
    layers.extend(mods.iter());
    let mut content = load(spec, &layers, &LoadOptions::default(), &mut sources)?;
    content.doc("dialogue", &mut sources)?;
    let Some(DocWire::File(v)) = content.value("dialogue") else {
        panic!("one file");
    };
    Ok(v)
}

fn check_nullable(spec: &ContentSpec, base_json: &str, patches: &[(&str, Value, &str)]) -> Report {
    let mut sources = SourceMap::new();
    let root = open(
        MemorySource::new("root")
            .with("mod.json", support::manifest("base", "base", json!({})))
            .with("data/dialogue.json", base_json),
        &mut sources,
    );
    let mods: Vec<_> = patches
        .iter()
        .map(|(id, rel, body)| {
            open(
                overlay(id, rel.clone(), &[("patches/data/dialogue.json", body)]),
                &mut sources,
            )
        })
        .collect();
    let mut layers: Vec<_> = vec![&root];
    layers.extend(mods.iter());
    check(spec, &layers, &LoadOptions::default(), &mut sources)
}

#[test]
fn nullable_nested_sites_expand_when_present_and_refuse_when_absent_or_null() {
    for lazy in [false, true] {
        let spec = nullable_spec(lazy);
        let present = r#"{
            "title": "Main",
            "system_messages": {"messages": {"ok": {"speaker": "sys", "text": ["OK"]}}},
            "opt_table": {"k": {"speaker": "s", "text": ["T"]}},
            "opt_rows": {"r1": {"speaker": "r", "text": ["R"]}, "r_null": null}
        }"#;
        let out = load_nullable(
            &spec,
            present,
            &[(
                "edit",
                json!({}),
                r#"{
                    "system_messages": {"messages": {"ok": {"say": "A|B"}, "$add": {"err": {"speaker": "sys", "say": "Err"}}}},
                    "opt_table": {"k": {"say": "NewT"}},
                    "opt_rows": {"r1": {"say": "NewR"}}
                }"#,
            )],
        )
        .expect("expands across nullable sites");
        assert_eq!(
            out["system_messages"]["messages"]["ok"]["text"],
            json!(["A", "B"])
        );
        assert_eq!(
            out["system_messages"]["messages"]["err"]["text"],
            json!(["Err"])
        );
        assert_eq!(out["opt_table"]["k"]["text"], json!(["NewT"]));
        assert_eq!(out["opt_rows"]["r1"]["text"], json!(["NewR"]));

        // Null or omitted enclosing struct refuses shorthands (sparse and `$add`) as SparseOnAbsent at the nullable field.
        for base in [
            r#"{"title": "Main", "system_messages": null}"#,
            r#"{"title": "Main"}"#,
        ] {
            for patch in [
                r#"{"system_messages": {"messages": {"ok": {"say": "Hi"}}}}"#,
                r#"{"system_messages": {"messages": {"$add": {"ok": {"speaker": "sys", "say": "Hi"}}}}}"#,
            ] {
                let report = load_nullable(&spec, base, &[("m", json!({}), patch)])
                    .expect_err("absent or null refuses sparse shorthand");
                let err = only(&report);
                assert!(
                    matches!(
                        &*err.kind,
                        KitPackErrorKind::Patch(PatchErrorKind::SparseOnAbsent)
                    ),
                    "lazy={lazy} base={base} patch={patch}: {err:?}"
                );
                assert_eq!(err.pointer(), "/system_messages");
            }
            // Setting `title` alone while leaving `system_messages` omitted/null works.
            let ok = load_nullable(&spec, base, &[("m", json!({}), r#"{"title": "Next"}"#)])
                .expect("unrelated edit succeeds");
            assert_eq!(ok["title"], json!("Next"));
        }

        // Null `opt_table` and null row in `opt_rows` also report SparseOnAbsent at the null target.
        let r_table = load_nullable(
            &spec,
            r#"{"title": "Main", "opt_table": null}"#,
            &[("m", json!({}), r#"{"opt_table": {"k": {"say": "Hi"}}}"#)],
        )
        .expect_err("null table");
        assert!(matches!(
            &*only(&r_table).kind,
            KitPackErrorKind::Patch(PatchErrorKind::SparseOnAbsent)
        ));
        assert_eq!(only(&r_table).pointer(), "/opt_table");

        let r_row = load_nullable(
            &spec,
            present,
            &[("m", json!({}), r#"{"opt_rows": {"r_null": {"say": "Hi"}}}"#)],
        )
        .expect_err("null row");
        assert!(matches!(
            &*only(&r_row).kind,
            KitPackErrorKind::Patch(PatchErrorKind::SparseOnAbsent)
        ));
        assert_eq!(only(&r_row).pointer(), "/opt_rows/r_null");

        // Missing row key in `opt_rows` still reports UnknownKey, and `$replace` carrying shorthand reports ShorthandWithoutBase.
        let r_missing = load_nullable(
            &spec,
            present,
            &[("m", json!({}), r#"{"opt_rows": {"nope": {"say": "Hi"}}}"#)],
        )
        .expect_err("missing row");
        assert!(matches!(
            &*only(&r_missing).kind,
            KitPackErrorKind::Patch(PatchErrorKind::UnknownKey)
        ));
        assert_eq!(only(&r_missing).pointer(), "/opt_rows/nope");

        let r_replace = load_nullable(
            &spec,
            r#"{"title": "Main", "system_messages": null}"#,
            &[("m", json!({}), r#"{"system_messages": {"$replace": {"messages": {"ok": {"speaker": "sys", "say": "Hi"}}}}}"#)],
        )
        .expect_err("$replace carrying shorthand");
        assert!(matches!(
            &*only(&r_replace).kind,
            KitPackErrorKind::ShorthandWithoutBase { codec: "say" }
        ));
        assert_eq!(
            only(&r_replace).pointer(),
            "/system_messages/$replace/messages/ok/say"
        );

        // Two-layer sequence: layer 1 brings `system_messages` into existence; layer 2 expands shorthand on it.
        let brought = load_nullable(
            &spec,
            r#"{"title": "Main", "system_messages": null}"#,
            &[
                ("a", json!({}), r#"{"system_messages": {"$replace": {"messages": {"ok": {"speaker": "sys", "text": ["Init"]}}}}}"#),
                ("b", json!({"load_after": ["a"]}), r#"{"system_messages": {"messages": {"ok": {"say": "Updated"}}}}"#),
            ],
        )
        .expect("layer b expands after layer a sets struct");
        assert_eq!(
            brought["system_messages"]["messages"]["ok"]["text"],
            json!(["Updated"])
        );

        // Two-layer sequence: layer 1 nulls `system_messages`; layer 2 shorthand fails as SparseOnAbsent.
        let nulled = load_nullable(
            &spec,
            present,
            &[
                ("a", json!({}), r#"{"system_messages": null}"#),
                (
                    "b",
                    json!({"load_after": ["a"]}),
                    r#"{"system_messages": {"messages": {"ok": {"say": "Hi"}}}}"#,
                ),
            ],
        )
        .expect_err("layer b fails after layer a nulls struct");
        assert!(matches!(
            &*only(&nulled).kind,
            KitPackErrorKind::Patch(PatchErrorKind::SparseOnAbsent)
        ));
        assert_eq!(only(&nulled).pointer(), "/system_messages");
    }
}

#[test]
fn absent_or_null_complete_value_shorthands_agree_between_eager_and_lazy() {
    for lazy in [false, true] {
        let spec = nullable_spec(lazy);
        let null_base =
            r#"{"title": "Main", "system_messages": null, "groups": null, "opt_rows": {}}"#;
        let omitted_base = r#"{"title": "Main", "opt_rows": {}}"#;

        for base in [null_base, omitted_base] {
            for (patch, pointer) in [
                (
                    r#"{"groups": {"$add": {"g2": {"entries": {"x": {"speaker": "s", "say": "X"}}}}}}"#,
                    "/groups/$add/g2/entries/x/say",
                ),
                (
                    r#"{"system_messages": {"messages": {"$replace": {"ok": {"speaker": "sys", "say": "Hi"}}}}}"#,
                    "/system_messages/messages/$replace/ok/say",
                ),
                (
                    r#"{"system_messages": {"messages": {"ok": {"$replace": {"speaker": "sys", "say": "Hi"}}}}}"#,
                    "/system_messages/messages/ok/$replace/say",
                ),
                (
                    r#"{"system_messages": {"messages": {"a": {"say": "Hi"}, "b": {"$replace": {"speaker": "sys", "say": "Bad"}}}}}"#,
                    "/system_messages/messages/b/$replace/say",
                ),
            ] {
                let report = load_nullable(&spec, base, &[("m", json!({}), patch)])
                    .expect_err("complete-value shorthand must fail");
                let err = only(&report);
                assert!(
                    matches!(
                        &*err.kind,
                        KitPackErrorKind::ShorthandWithoutBase { codec: "say" }
                    ),
                    "lazy={lazy} base={base} patch={patch}: {err:?}"
                );
                assert_eq!(
                    err.pointer(),
                    pointer,
                    "lazy={lazy} base={base} patch={patch}"
                );
            }
        }

        // Non-nullable optional container agrees between eager and lazy for nested `$replace`,
        // sparse shorthands, and bound `$add` shorthands.
        for (patch, pointer) in [
            (
                r#"{"plain_opt": {"messages": {"$replace": {"ok": {"speaker": "sys", "say": "Hi"}}}}}"#,
                "/plain_opt/messages/$replace/ok/say",
            ),
            (
                r#"{"opt_rows": {"nope": {"$replace": {"speaker": "r", "say": "Hi"}}}}"#,
                "/opt_rows/nope/$replace/say",
            ),
        ] {
            let report = load_nullable(&spec, omitted_base, &[("m", json!({}), patch)])
                .expect_err("nested $replace shorthand must fail");
            let err = only(&report);
            assert!(
                matches!(
                    &*err.kind,
                    KitPackErrorKind::ShorthandWithoutBase { codec: "say" }
                ),
                "lazy={lazy} patch={patch}: {err:?}"
            );
            assert_eq!(err.pointer(), pointer, "lazy={lazy} patch={patch}");
        }

        for patch in [
            r#"{"plain_opt": {"messages": {"ok": {"say": "Hi"}}}}"#,
            r#"{"plain_opt": {"messages": {"$add": {"ok": {"speaker": "sys", "say": "Hi"}}}}}"#,
        ] {
            let report = load_nullable(&spec, omitted_base, &[("m", json!({}), patch)])
                .expect_err("absent optional struct refuses sparse/bound-$add shorthand");
            let err = only(&report);
            assert!(
                matches!(
                    &*err.kind,
                    KitPackErrorKind::Patch(PatchErrorKind::SparseOnAbsent)
                ),
                "lazy={lazy} patch={patch}: {err:?}"
            );
            assert_eq!(err.pointer(), "/plain_opt");
        }
    }
}

#[test]
fn sibling_order_and_shape_errors_agree_between_eager_and_lazy() {
    for lazy in [false, true] {
        let spec = nullable_spec(lazy);
        let base = r#"{
            "title": "Main",
            "opt_rows": {"r1": {"speaker": "r", "text": ["R"]}, "r_null": null}
        }"#;

        for (patch, pointer) in [
            (
                r#"{"opt_rows": {"nope": {"say": "Hi"}, "zz": {"$replace": {"speaker": "r", "say": "Hi"}}}}"#,
                "/opt_rows/zz/$replace/say",
            ),
            (
                r#"{"opt_rows": {"aa": {"$replace": {"speaker": "r", "say": "Hi"}}, "nope": {"say": "Hi"}}}"#,
                "/opt_rows/aa/$replace/say",
            ),
            (
                r#"{"opt_rows": {"r_null": {"say": "Hi"}, "zz": {"$replace": {"speaker": "r", "say": "Hi"}}}}"#,
                "/opt_rows/zz/$replace/say",
            ),
            (
                r#"{"plain_opt": {"messages": {"ok": {"say": "Hi"}}}, "system_messages": {"messages": {"$replace": {"ok": {"speaker": "sys", "say": "Hi"}}}}}"#,
                "/system_messages/messages/$replace/ok/say",
            ),
        ] {
            for (mode, report) in [
                (
                    "load",
                    load_nullable(&spec, base, &[("m", json!({}), patch)])
                        .expect_err("load must fail"),
                ),
                (
                    "check",
                    check_nullable(&spec, base, &[("m", json!({}), patch)]),
                ),
            ] {
                let err = only(&report);
                assert!(
                    matches!(
                        &*err.kind,
                        KitPackErrorKind::ShorthandWithoutBase { codec: "say" }
                    ),
                    "lazy={lazy} mode={mode} patch={patch}: {err:?}"
                );
                assert_eq!(
                    err.pointer(),
                    pointer,
                    "lazy={lazy} mode={mode} patch={patch}"
                );
            }
        }

        let bad_shape = r#"{"opt_rows": {"nope": {"say": "Hi"}, "zz": {"speaker": 5}}}"#;
        for (mode, report) in [
            (
                "load",
                load_nullable(&spec, base, &[("m", json!({}), bad_shape)])
                    .expect_err("load must fail"),
            ),
            (
                "check",
                check_nullable(&spec, base, &[("m", json!({}), bad_shape)]),
            ),
        ] {
            let err = only(&report);
            assert!(
                matches!(
                    &*err.kind,
                    KitPackErrorKind::Patch(PatchErrorKind::WrongType(Expected::String))
                ),
                "lazy={lazy} mode={mode}: {err:?}"
            );
            assert_eq!(
                err.pointer(),
                "/opt_rows/zz/speaker",
                "lazy={lazy} mode={mode}"
            );
        }
    }
}
