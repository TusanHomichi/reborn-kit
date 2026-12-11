//! What a pack touched decides its save scope, and what it copies or
//! rewrites from the root decides whether it may be shared.

mod support;

use kit_diag::SourceMap;
use kit_pack::discovery::OpenPack;
use kit_pack::error::Seg;
use kit_pack::loader::{Content, LoadOptions, load};
use kit_pack::manifest::PackId;
use kit_pack::report::KitPackErrorKind;
use kit_pack::saves::{
    AssetPattern, PresentationPolicy, SaveCause, SaveScope, profile_slug, save_plan,
};
use kit_pack::share::{Derived, ShareError, ShareNotice, audit_shareability, ensure_shareable};
use kit_pack::source::{MemorySource, RelPath};
use serde_json::json;
use support::*;

const MAP_ART: PresentationPolicy = PresentationPolicy {
    patterns: &[AssetPattern {
        dir: "maps",
        extensions: &["png"],
    }],
};

fn id(raw: &str) -> PackId {
    PackId::new(raw).expect("id")
}

#[test]
fn art_only_packs_keep_vanilla_saves_and_other_assets_isolate_them() {
    let mut sources = SourceMap::new();
    let root = open(root_source(), &mut sources);
    let skin = open(
        overlay("skin", json!({}), &[("assets/maps/field.png", "x")]),
        &mut sources,
    );
    let hero = open(
        overlay("hero", json!({}), &[("assets/art/hero.png", "x")]),
        &mut sources,
    );
    let content = load(
        &content_spec(),
        &[&root, &skin, &hero],
        &LoadOptions::default(),
        &mut sources,
    )
    .expect("loads");
    let plan = save_plan(&content, &MAP_ART);
    assert_eq!(plan.art_only, [id("skin")]);
    assert_eq!(
        plan.affecting,
        [(
            id("hero"),
            vec![SaveCause::Asset {
                target: RelPath::parse("art/hero.png").expect("path")
            }]
        )]
    );
    assert_eq!(
        plan.scope,
        SaveScope::Profile {
            slug: "hero".into()
        }
    );
}

/// A game may promise that a document family holds only what the player
/// sees: patching it, or adding a member, then keeps vanilla saves, while a
/// game-state document still isolates them.
#[test]
fn patches_to_presentation_only_documents_keep_vanilla_saves() {
    let spec = builder()
        .open_family("maps")
        .presentation_only("maps")
        .build()
        .expect("valid spec");
    let mut sources = SourceMap::new();
    let root = open(root_source(), &mut sources);
    let tint = open(
        overlay(
            "tint",
            json!({}),
            &[
                ("patches/maps/cave.json", r#"{"palette": 9}"#),
                (
                    "patches/maps/den.json",
                    r#"{"name": "den", "palette": 1, "tiles": [[0]]}"#,
                ),
            ],
        ),
        &mut sources,
    );
    let prices = open(
        overlay(
            "prices",
            json!({}),
            &[("patches/data/items.json", r#"{"1": {"price": 11}}"#)],
        ),
        &mut sources,
    );
    let content = load(
        &spec,
        &[&root, &tint, &prices],
        &LoadOptions::default(),
        &mut sources,
    )
    .expect("loads");
    let plan = save_plan(&content, &MAP_ART);
    assert_eq!(plan.art_only, [id("tint")]);
    assert_eq!(
        plan.affecting,
        [(
            id("prices"),
            vec![SaveCause::Patch {
                target: RelPath::parse("data/items.json").expect("path")
            }]
        )]
    );
    // Without the promise the same packs both isolate saves.
    let content = load(
        &open_content_spec(),
        &[&root, &tint, &prices],
        &LoadOptions::default(),
        &mut sources,
    )
    .expect("loads");
    let plan = save_plan(&content, &MAP_ART);
    assert!(plan.art_only.is_empty(), "{plan:?}");
    assert_eq!(plan.affecting[0].0, id("tint"));
    assert_eq!(
        plan.affecting[0].1,
        [
            SaveCause::Patch {
                target: RelPath::parse("maps/cave.json").expect("path")
            },
            SaveCause::Added {
                target: RelPath::parse("maps/den.json").expect("path")
            },
        ]
    );
}

/// The game extension sees the pack's kind: the same `new_start` flag is
/// the vanilla game's own start on the base root and a new start on an
/// overlay.
#[test]
fn a_game_extension_decides_with_the_pack_kind() {
    let mut sources = SourceMap::new();
    let root_src = root_source().with(
        "mod.json",
        manifest(
            "base",
            "base",
            json!({"game": {"testgame": {"new_start": true}}}),
        ),
    );
    let root = open(root_src, &mut sources);
    let start = open(
        overlay(
            "start",
            json!({"game": {"testgame": {"new_start": true}}}),
            &[("assets/maps/field.png", "x")],
        ),
        &mut sources,
    );
    let content = load(
        &content_spec(),
        &[&root],
        &LoadOptions::default(),
        &mut sources,
    )
    .expect("loads");
    assert_eq!(save_plan(&content, &MAP_ART).scope, SaveScope::Vanilla);
    let content = load(
        &content_spec(),
        &[&root, &start],
        &LoadOptions::default(),
        &mut sources,
    )
    .expect("loads");
    let plan = save_plan(&content, &MAP_ART);
    assert_eq!(
        plan.affecting,
        [(id("start"), vec![SaveCause::GameExtension])]
    );
}

#[test]
fn long_profile_slugs_are_shortened_with_a_fnv_1a_hash() {
    let ids = [
        id("aaaaaaaaaaaaaaaaaaaa"),
        id("bbbbbbbbbbbbbbbbbbbb"),
        id("cccccccccccccccccccc"),
    ];
    let refs: Vec<&PackId> = ids.iter().collect();
    // FNV-1a 64 over each id's bytes, one extra multiply after each id.
    assert_eq!(
        profile_slug(&refs).as_deref(),
        Some("aaaaaaaaaaaaaaaa~3mods~00c0984f9ecafc4f")
    );
}

fn root_content(root: &OpenPack<TestExt>, sources: &mut SourceMap) -> Content {
    load(&content_spec(), &[root], &LoadOptions::default(), sources).expect("root loads")
}

fn audit(root: MemorySource, files: &[(&str, &str)]) -> Vec<ShareNotice> {
    let mut sources = SourceMap::new();
    let root = open(root, &mut sources);
    let mut content = root_content(&root, &mut sources);
    let pack = open(overlay("share", json!({}), files), &mut sources);
    audit_shareability(&content_spec(), &pack, &root, &mut content, &mut sources).expect("audits")
}

fn at(notices: &[ShareNotice]) -> Vec<(&'static str, String, Vec<Seg>)> {
    notices
        .iter()
        .map(|n| match n {
            ShareNotice::WholeRootList { file, path } => ("list", file.to_string(), path.clone()),
            ShareNotice::WholeRootTable { file, path } => ("table", file.to_string(), path.clone()),
            ShareNotice::ResizedRootGrid { file, path } => ("grid", file.to_string(), path.clone()),
            other => panic!("unexpected {other:?}"),
        })
        .collect()
}

#[test]
fn whole_writes_over_root_data_are_derived_content() {
    let field = |f: &str| Seg::Field(f.into());
    let notices = audit(
        root_source().with(
            "data/dialogue/quiet.json",
            r#"{"shh": {"speaker": "monk", "text": []}}"#,
        ),
        &[
            (
                "patches/data/items.json",
                r#"{"$replace": [{"id": 1, "name": "Herb", "price": 1}]}"#,
            ),
            (
                "patches/data/dialogue/town.json",
                r#"{"hello": {"text": ["Stop."]}}"#,
            ),
            (
                "patches/data/dialogue/quiet.json",
                r#"{"shh": {"text": ["Hm."]}}"#,
            ),
            (
                "patches/maps/field.json",
                r#"{"tiles": {"$replace": [[1, 1, 1]]}}"#,
            ),
            (
                "patches/maps/cave.json",
                r#"{"tiles": {"$replace": [[4]]}}"#,
            ),
        ],
    );
    assert_eq!(
        at(&notices),
        [
            (
                "list",
                "patches/data/dialogue/town.json".to_owned(),
                vec![Seg::Key(kit_pack::key::Key::str("hello")), field("text")]
            ),
            ("table", "patches/data/items.json".to_owned(), Vec::new()),
            (
                "grid",
                "patches/maps/field.json".to_owned(),
                vec![field("tiles")]
            ),
        ],
        "an empty root list, an equal-size grid and edits are not derived"
    );
}

#[test]
fn replacing_an_empty_root_table_derives_nothing() {
    let root = MemorySource::new("root")
        .with("mod.json", manifest("base", "base", json!({})))
        .with("data/items.json", "[]")
        .with(
            "data/dialogue/town.json",
            r#"{"hello": {"speaker": "guard", "text": ["Halt."]}}"#,
        );
    let notices = audit(
        root,
        &[(
            "patches/data/items.json",
            r#"{"$replace": [{"id": 1, "name": "Herb", "price": 1}]}"#,
        )],
    );
    assert!(notices.is_empty(), "{notices:?}");
}

#[test]
fn a_root_copy_is_refused_as_a_leak_not_as_derived_content() {
    let mut sources = SourceMap::new();
    let root = open(root_source(), &mut sources);
    let mut content = root_content(&root, &mut sources);
    let copy = open(
        overlay(
            "copy",
            json!({}),
            &[("assets/art/hero.png", "not really a png")],
        ),
        &mut sources,
    );
    let Err(ShareError::Refused { notices, errors }) = ensure_shareable(
        &content_spec(),
        &copy,
        &root,
        &mut content,
        Derived::Refuse,
        &mut sources,
    ) else {
        panic!("a leak is refused")
    };
    assert!(matches!(
        notices[..],
        [ShareNotice::IdenticalRootAsset { .. }]
    ));
    assert!(
        !errors
            .iter()
            .any(|e| matches!(*e.kind, KitPackErrorKind::DerivedContent { .. })),
        "{errors:?}"
    );
}

#[test]
fn an_added_member_copying_a_root_member_is_refused_as_a_leak() {
    let mut sources = SourceMap::new();
    let root = open(root_source(), &mut sources);
    let spec = open_content_spec();
    let mut content = load(&spec, &[&root], &LoadOptions::default(), &mut sources).expect("root");
    let copy = |body: &str| {
        overlay(
            "copy",
            json!({}),
            &[
                ("patches/maps/den.json", body),
                ("assets/new.png", "own art"),
            ],
        )
    };
    // Reformatting does not make a copy one's own.
    let cave = "{\"name\": \"cave\",\n \"palette\": 7, \"tiles\": [[3]]}";
    let pack = open(copy(cave), &mut sources);
    let Err(ShareError::Refused { notices, .. }) = ensure_shareable(
        &spec,
        &pack,
        &root,
        &mut content,
        Derived::Allow,
        &mut sources,
    ) else {
        panic!("a copied root member is refused even with the derived opt-in")
    };
    let path = |p: &str| RelPath::parse(p).expect("path");
    assert_eq!(
        notices,
        [ShareNotice::CopiedRootMember {
            path: path("maps/den.json"),
            of: path("maps/cave.json"),
        }]
    );
    let own = open(
        copy(r#"{"name": "den", "palette": 7, "tiles": [[3]]}"#),
        &mut sources,
    );
    let notes = ensure_shareable(
        &spec,
        &own,
        &root,
        &mut content,
        Derived::Refuse,
        &mut sources,
    )
    .expect("an added member of its own is shareable");
    assert!(notes.is_empty(), "{notes:?}");
}
