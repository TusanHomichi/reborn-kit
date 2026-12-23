//! Integration tests for Slice 3: `PackManifest` builder/compact JSON,
//! `ResolvedPlan` presentation + `ModDraft`, `kit_pack::scaffold`, and
//! `kit_pack::schema::SchemaSet`.

use kit_diag::{FileId, parse};
use kit_pack::content::ContentSpec;
use kit_pack::manifest::{GameExt, ManifestBuildError, PackId, PackKind, PackManifest, Relations};
use kit_pack::num::FloatPolicy;
use kit_pack::report::{KitPackError, KitPackErrorKind};
use kit_pack::resolver::{
    Candidate, MissingDependency, MissingProblem, ModDraft, ModEntry, ModInfo, PlanStatus,
    ResolveInput, Strategy, resolve,
};
use kit_pack::scaffold::{relative_posix_path, resolve_schema_root, vscode_schema_settings};
use kit_pack::schema::{SchemaCheckIssue, SchemaSet, SchemaSetError};
use kit_pack::source::{SourceError, SourceErrorKind};
use kit_pack::ty::{DocSpec, Extras, FieldDef, Layout, PackSpec, StructTy, Ty};
use semver::{Version, VersionReq};
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::Path;

#[derive(Debug, Default, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct DemoExt {
    #[serde(default)]
    flag: bool,
}

impl GameExt for DemoExt {
    const NAMESPACE: &'static str = "demo";
}

fn id(s: &str) -> PackId {
    PackId::new(s).expect("valid pack id")
}

#[test]
fn manifest_builder_round_trips_and_compact_game_omits_default_only() {
    let overlay =
        PackManifest::<DemoExt>::try_new("demo-mod", "Demo Mod", "1.2.3", PackKind::Overlay)
            .expect("valid manifest")
            .with_authors(vec!["Author".to_owned()])
            .with_description("Overlay pack")
            .with_load_after(id("dep-a"));

    let full_text = overlay.to_json_pretty().expect("serialize full");
    assert!(full_text.ends_with('\n'));
    assert!(full_text.contains("\"game\""));
    let parsed_full = PackManifest::<DemoExt>::from_node(
        FileId::SYNTHETIC,
        &parse(FileId::SYNTHETIC, &full_text).expect("json"),
    )
    .expect("parse full");
    assert_eq!(parsed_full, overlay);

    let compact_text = overlay
        .to_json_pretty_compact_game()
        .expect("serialize compact");
    assert!(!compact_text.contains("\"game\""));
    let parsed_compact = PackManifest::<DemoExt>::from_node(
        FileId::SYNTHETIC,
        &parse(FileId::SYNTHETIC, &compact_text).expect("json"),
    )
    .expect("parse compact");
    assert_eq!(parsed_compact, overlay);

    let with_flag = overlay.clone().with_game(DemoExt { flag: true });
    let compact_non_default = with_flag
        .to_json_pretty_compact_game()
        .expect("serialize non-default");
    assert!(compact_non_default.contains("\"game\""));
    assert!(compact_non_default.contains("\"flag\": true"));

    let base = PackManifest::<DemoExt>::try_new("demo-base", "Demo Base", "1.0.0", PackKind::Base)
        .expect("valid base");
    let base_text = base.to_json_pretty_compact_game().expect("serialize base");
    let parsed_base = PackManifest::<DemoExt>::from_node(
        FileId::SYNTHETIC,
        &parse(FileId::SYNTHETIC, &base_text).expect("json"),
    )
    .expect("parse base");
    assert_eq!(parsed_base, base);

    assert!(matches!(
        PackManifest::<DemoExt>::try_new("BAD ID", "x", "1.0.0", PackKind::Overlay),
        Err(ManifestBuildError::Id(_))
    ));
    assert!(matches!(
        PackManifest::<DemoExt>::try_new("good-id", "x", "not-semver", PackKind::Overlay),
        Err(ManifestBuildError::Version(_))
    ));
}

#[test]
fn resolver_presentation_unreadable_guard_and_mod_draft() {
    let base_info = ModInfo {
        id: id("base"),
        version: Version::new(1, 0, 0),
        kind: PackKind::Base,
        relations: Relations::default(),
        source: "base".to_owned(),
    };
    let a = ModInfo {
        id: id("mod-a"),
        version: Version::new(1, 0, 0),
        kind: PackKind::Overlay,
        relations: Relations::default(),
        source: "mods/mod-a".to_owned(),
    };
    let mut b_rel = Relations::default();
    b_rel.load_after.insert(id("mod-a"));
    let b = ModInfo {
        id: id("mod-b"),
        version: Version::new(1, 0, 0),
        kind: PackKind::Overlay,
        relations: b_rel,
        source: "mods/mod-b".to_owned(),
    };

    // Player put mod-b before mod-a -> NeedsReorder with suggestion.
    let saved = vec![
        ModEntry {
            id: id("mod-b"),
            enabled: true,
        },
        ModEntry {
            id: id("mod-a"),
            enabled: true,
        },
    ];
    let plan = resolve(
        &ResolveInput {
            default_root: Some(&id("base")),
            roots: std::slice::from_ref(&base_info),
            candidates: &[Candidate::Valid(a.clone()), Candidate::Valid(b.clone())],
            entries: &saved,
        },
        Strategy::MinimalDisplacement,
    );
    assert_eq!(plan.status, PlanStatus::NeedsReorder);
    assert!(!plan.has_unreadable());
    let summary = plan.describe_plan();
    assert!(summary.contains("load order refused:"));
    assert!(summary.contains("suggested order: mod-a, mod-b"));

    let mut draft = ModDraft::from_plan(Some(id("base")), &saved, &plan);
    assert!(draft.apply_suggestion(&plan));
    assert!(!draft.apply_suggestion(&plan)); // idempotent
    assert_eq!(draft.entries[0].id, id("mod-a"));
    assert_eq!(draft.entries[1].id, id("mod-b"));

    // Relative movement and toggle.
    assert!(!draft.move_by(&id("mod-a"), -1));
    assert!(draft.move_by(&id("mod-a"), 1));
    assert_eq!(draft.entries[0].id, id("mod-b"));
    assert!(draft.move_to(&id("mod-a"), 0));
    assert_eq!(draft.entries[0].id, id("mod-a"));
    assert!(draft.toggle(&id("mod-b"), false));
    assert!(!draft.toggle(&id("mod-b"), false));

    // Unreadable candidate preserves saved list verbatim and refuses entries_to_save.
    let unreadable_error = KitPackError::new(
        KitPackErrorKind::Source(SourceError {
            source_label: "mods/broken".to_owned(),
            path: None,
            kind: SourceErrorKind::Io(std::io::ErrorKind::PermissionDenied),
        }),
        None,
    );
    let saved_with_extra = vec![
        ModEntry {
            id: id("missing-mod"),
            enabled: false,
        },
        ModEntry {
            id: id("mod-a"),
            enabled: true,
        },
    ];
    let unread_plan = resolve(
        &ResolveInput {
            default_root: Some(&id("base")),
            roots: &[base_info],
            candidates: &[
                Candidate::Valid(a),
                Candidate::Invalid {
                    source: "mods/broken".to_owned(),
                    id: None,
                    error: unreadable_error,
                },
            ],
            entries: &saved_with_extra,
        },
        Strategy::MinimalDisplacement,
    );
    assert!(unread_plan.has_unreadable());
    assert_eq!(
        unread_plan.effective_entries(&saved_with_extra),
        saved_with_extra
    );
    assert!(unread_plan.entries_to_save(&saved_with_extra).is_err());
    let notice = unread_plan
        .describe_adjustments()
        .expect("unreadable adjustment notice");
    assert!(notice.contains("missing-mod"));
    assert!(notice.contains("could not be read"));

    // Display formatting for MissingProblem / MissingDependency.
    let dep = MissingDependency {
        dependent: id("mod-b"),
        dependency: id("mod-a"),
        range: VersionReq::parse("^2.0").expect("req"),
        problem: MissingProblem::Incompatible {
            found: Version::new(1, 0, 0),
        },
    };
    assert_eq!(
        dep.to_string(),
        "`mod-b` requires `mod-a` ^2.0 (is installed at version 1.0.0)"
    );

    // Duplicate saved entry, auto-placed new mod, and root replacement all appear in adjustments.
    let tc = ModInfo {
        id: id("tc-root"),
        version: Version::new(1, 0, 0),
        kind: PackKind::TotalConversion,
        relations: Relations::default(),
        source: "mods/tc-root".to_owned(),
    };
    let mut c_rel = Relations::default();
    c_rel.load_before.insert(id("mod-b"));
    let c = ModInfo {
        id: id("mod-c"),
        version: Version::new(1, 0, 0),
        kind: PackKind::Overlay,
        relations: c_rel,
        source: "mods/mod-c".to_owned(),
    };
    let dup_saved = vec![
        ModEntry {
            id: id("tc-root"),
            enabled: true,
        },
        ModEntry {
            id: id("mod-b"),
            enabled: true,
        },
        ModEntry {
            id: id("mod-b"),
            enabled: false,
        },
    ];
    let adj_plan = resolve(
        &ResolveInput {
            default_root: Some(&id("base")),
            roots: &[ModInfo {
                id: id("base"),
                version: Version::new(1, 0, 0),
                kind: PackKind::Base,
                relations: Relations::default(),
                source: "base".to_owned(),
            }],
            candidates: &[
                Candidate::Valid(tc),
                Candidate::Valid(ModInfo {
                    id: id("mod-b"),
                    version: Version::new(1, 0, 0),
                    kind: PackKind::Overlay,
                    relations: Relations::default(),
                    source: "mods/mod-b".to_owned(),
                }),
                Candidate::Valid(c),
            ],
            entries: &dup_saved,
        },
        Strategy::MinimalDisplacement,
    );
    let adj_text = adj_plan
        .describe_adjustments()
        .expect("must describe duplicate, placed, and root replacement");
    assert!(adj_text.contains("duplicate mod list entries were dropped: mod-b"));
    assert!(adj_text.contains("new packs were placed to satisfy load rules: mod-c"));
    assert!(adj_text.contains("`tc-root` replaces default root `base`"));
}

#[test]
fn scaffold_helpers_compute_relative_paths_resolve_root_and_render_vscode() {
    assert_eq!(
        relative_posix_path(Path::new("/a/b/c"), Path::new("/a/b/c")),
        "."
    );
    assert_eq!(
        relative_posix_path(
            Path::new("/repo/mods/my-mod"),
            Path::new("/repo/docs/schemas")
        ),
        "../../docs/schemas"
    );
    assert_eq!(
        relative_posix_path(Path::new("mods/demo"), Path::new("docs/schemas")),
        "../../docs/schemas"
    );
    assert_eq!(
        relative_posix_path(Path::new("/repo/mods"), Path::new("/repo/../schemas")),
        "../../schemas"
    );

    let tmp = tempfile::tempdir().expect("tempdir");
    let schemas = tmp.path().join("docs/schemas");
    let mod_dir = tmp.path().join("mods/demo");
    fs::create_dir_all(&schemas).expect("mkdir schemas");
    fs::create_dir_all(&mod_dir).expect("mkdir mod");
    fs::write(schemas.join("mod.schema.json"), "{}\n").expect("write probe");

    let discovered = resolve_schema_root(
        &mod_dir,
        None,
        &["docs/schemas", "schemas"],
        "mod.schema.json",
        "../../fallback",
    );
    assert_eq!(discovered, "../../docs/schemas");

    // Non-existent target directory still discovers schemas via its existing ancestor.
    let future_mod_dir = tmp.path().join("mods/not-created-yet");
    let discovered_missing = resolve_schema_root(
        &future_mod_dir,
        None,
        &["docs/schemas", "schemas"],
        "mod.schema.json",
        "../../fallback",
    );
    assert_eq!(discovered_missing, "../../docs/schemas");

    // Symlinked ancestor followed by `..` and missing tail resolves against
    // the symlink target's real parent rather than collapsing `..` lexically.
    #[cfg(unix)]
    {
        let real_root = tempfile::tempdir().expect("real_root");
        let real_schemas = real_root.path().join("schemas");
        let real_sub = real_root.path().join("sub");
        fs::create_dir_all(&real_schemas).expect("mkdir real_schemas");
        fs::create_dir_all(&real_sub).expect("mkdir real_sub");
        fs::write(real_schemas.join("probe.schema.json"), "{}\n").expect("probe");

        let link_holder = tempfile::tempdir().expect("link_holder");
        let link = link_holder.path().join("link");
        std::os::unix::fs::symlink(&real_sub, &link).expect("symlink");

        let via_link = link.join("../future-mod");
        let resolved = resolve_schema_root(
            &via_link,
            None,
            &["schemas"],
            "probe.schema.json",
            "fallback",
        );
        assert_eq!(resolved, "../schemas");
    }

    let fallback = resolve_schema_root(
        &mod_dir,
        None,
        &["nonexistent"],
        "nope.schema.json",
        "../../fallback",
    );
    assert_eq!(fallback, "../../fallback");

    let settings =
        vscode_schema_settings("../../docs/schemas/", &[("mod.schema.json", "/mod.json")]);
    assert!(settings.ends_with('\n'));
    let parsed: serde_json::Value = serde_json::from_str(&settings).expect("valid json");
    assert_eq!(
        parsed["json.schemas"][0]["url"],
        "../../docs/schemas/mod.schema.json"
    );
    assert_eq!(parsed["json.schemas"][0]["fileMatch"][0], "/mod.json");
}

#[test]
fn schema_set_writes_checks_prunes_stale_and_rejects_traversal() {
    let mut docs = BTreeMap::new();
    docs.insert(
        "items".to_owned(),
        DocSpec {
            root: Ty::Struct(StructTy::of(vec![(
                "name",
                FieldDef::req(Ty::Str {
                    max_chars: 32,
                    charset: None,
                }),
            )])),
            floats: FloatPolicy::Disallow,
            layout: Layout::File,
            extras: Extras::Refuse,
        },
    );
    let pack_spec = PackSpec {
        docs,
        budgets: Vec::new(),
    };
    let content_spec = ContentSpec::builder(pack_spec.clone())
        .file("items", "data/items.json")
        .build()
        .expect("valid content spec");

    let no_caps = BTreeSet::new();
    let mut set = SchemaSet::new();
    set.insert_manifest::<DemoExt>("mod.schema.json")
        .insert_pack_docs(&pack_spec, &no_caps)
        .expect("no collisions")
        .insert_content_patches(&content_spec, &no_caps, |d| {
            format!("patches/{d}.patch.schema.json")
        })
        .expect("no patch collisions");

    // Bulk collision detection (`items` + `items.patch` collide on `items.patch.schema.json`).
    let mut colliding_docs = BTreeMap::new();
    for doc_name in ["items", "items.patch"] {
        colliding_docs.insert(
            doc_name.to_owned(),
            DocSpec {
                root: Ty::Bool,
                floats: FloatPolicy::Disallow,
                layout: Layout::File,
                extras: Extras::Refuse,
            },
        );
    }
    let colliding_spec = PackSpec {
        docs: colliding_docs,
        budgets: Vec::new(),
    };
    let mut empty = SchemaSet::new();
    assert_eq!(
        empty.insert_pack_docs(&colliding_spec, &no_caps),
        Err(SchemaSetError::Collision(
            "items.patch.schema.json".to_owned()
        ))
    );
    assert!(empty.entries().is_empty());

    let tmp = tempfile::tempdir().expect("tempdir");
    // Pre-seed a stale schema file and an unrelated README that must NOT be pruned.
    fs::write(tmp.path().join("obsolete.schema.json"), "{}\n").expect("stale");
    fs::write(tmp.path().join("README.md"), "keep me\n").expect("readme");

    // Failed write (destination is a directory) must NOT delete pre-existing stale schemas.
    let fail_dir = tempfile::tempdir().expect("fail_dir");
    fs::write(fail_dir.path().join("keep.schema.json"), "{}\n").expect("seed");
    fs::create_dir(fail_dir.path().join("mod.schema.json")).expect("blocking dir");
    assert!(set.write(fail_dir.path()).is_err());
    assert!(fail_dir.path().join("keep.schema.json").exists());

    let written = set.write(tmp.path()).expect("write schemas");
    assert_eq!(
        written,
        vec![
            "items.patch.schema.json",
            "items.schema.json",
            "mod.schema.json",
            "patches/items.patch.schema.json",
        ]
    );
    assert!(!tmp.path().join("obsolete.schema.json").exists());
    assert!(tmp.path().join("README.md").exists());
    assert!(set.check(tmp.path()).is_ok());

    // Modify one file, delete another, add a stale one -> check reports all three.
    fs::write(tmp.path().join("mod.schema.json"), "{}\n").expect("corrupt");
    fs::remove_file(tmp.path().join("items.schema.json")).expect("remove");
    fs::write(tmp.path().join("extra.schema.json"), "{}\n").expect("extra");
    let issues = set.check(tmp.path()).expect_err("must report issues");
    assert_eq!(
        issues,
        vec![
            SchemaCheckIssue::Missing("items.schema.json".to_owned()),
            SchemaCheckIssue::OutOfDate("mod.schema.json".to_owned()),
            SchemaCheckIssue::Stale("extra.schema.json".to_owned()),
        ]
    );

    // Traversal path is rejected before touching disk.
    let mut bad = SchemaSet::new();
    bad.insert("../escape.schema.json", json!({}));
    assert!(bad.write(tmp.path()).is_err());
    assert!(bad.check(tmp.path()).is_err());

    // Hidden symlink directory AND symlinked root with trailing `/` or `/.`
    // must be rejected by both `write` and `check`.
    #[cfg(unix)]
    {
        let outside = tempfile::tempdir().expect("outside");
        let sym_root = tempfile::tempdir().expect("sym_root");
        std::os::unix::fs::symlink(outside.path(), sym_root.path().join(".hidden"))
            .expect("create hidden symlink");
        let mut hidden_set = SchemaSet::new();
        hidden_set.insert(".hidden/escape.schema.json", json!({}));
        assert!(hidden_set.write(sym_root.path()).is_err());
        assert!(!outside.path().join("escape.schema.json").exists());
        assert!(hidden_set.check(sym_root.path()).is_err());

        let linked_root_holder = tempfile::tempdir().expect("linked_root_holder");
        let linked_root = linked_root_holder.path().join("schemas-link");
        std::os::unix::fs::symlink(outside.path(), &linked_root).expect("root symlink");
        let mut single = SchemaSet::new();
        single.insert("a.schema.json", json!({}));
        let trailing_slash = Path::new(&format!("{}/", linked_root.display())).to_path_buf();
        let trailing_dot = linked_root.join(".");
        assert!(single.write(&trailing_slash).is_err());
        assert!(single.write(&trailing_dot).is_err());
        assert!(single.check(&trailing_slash).is_err());
        assert!(single.check(&trailing_dot).is_err());
        assert!(!outside.path().join("a.schema.json").exists());
    }
}
