//! The loaded content's own surface: document listing and lookup, the
//! semantic history, typed rows of nested tables, conflicts across
//! documents, located refusals, optional documents and shorthands at
//! nested sites.

mod support;

use kit_diag::SourceMap;
use kit_pack::constraints::Violation;
use kit_pack::content::{ContentSpec, Site};
use kit_pack::discovery::{DiscoveryEntry, ScanPath, discover, discover_mods};
use kit_pack::error::{PatchErrorKind, Seg};
use kit_pack::key::{Key, KeyTy};
use kit_pack::loader::{Content, LoadOptions, check, load};
use kit_pack::num::FloatPolicy;
use kit_pack::report::{KitPackErrorKind, Report};
use kit_pack::source::MemorySource;
use kit_pack::ty::{
    DocSpec, Encoding, Extras, FieldDef, Layout, Order, PackSpec, Rows, StructTy, TableSpec, Ty,
};
use serde::Deserialize;
use serde_json::json;
use std::collections::BTreeMap;
use support::*;

fn load_set(
    spec: &ContentSpec,
    root: MemorySource,
    overlays: Vec<MemorySource>,
) -> (Result<Content, Report>, SourceMap) {
    let mut sources = SourceMap::new();
    let mut packs = vec![open(root, &mut sources)];
    for o in overlays {
        packs.push(open(o, &mut sources));
    }
    let refs: Vec<_> = packs.iter().collect();
    let result = load(spec, &refs, &LoadOptions::default(), &mut sources);
    (result, sources)
}

fn loaded(overlays: Vec<MemorySource>) -> (Result<Content, Report>, SourceMap) {
    load_set(&content_spec(), root_source(), overlays)
}

#[test]
fn documents_are_listed_with_their_state_and_unknown_ones_are_refused() {
    let (result, mut sources) = loaded(Vec::new());
    let mut content = result.expect("loads");
    let names: Vec<(String, bool)> = content
        .doc_names()
        .map(|(n, composed)| (n.to_owned(), composed))
        .collect();
    assert_eq!(
        names,
        [
            ("dialogue".to_owned(), true),
            ("items".to_owned(), true),
            ("maps/cave.json".to_owned(), false),
            ("maps/field.json".to_owned(), false),
        ]
    );
    let report = content.doc("maps/lake.json", &mut sources).unwrap_err();
    assert!(matches!(
        &*report.errors[0].kind,
        KitPackErrorKind::UnknownDoc { doc } if doc == "maps/lake.json"
    ));
    content
        .doc("maps/cave.json", &mut sources)
        .expect("lazy doc");
    assert!(
        content
            .doc_names()
            .any(|(n, composed)| n == "maps/cave.json" && composed)
    );
}

#[test]
fn an_empty_pack_list_is_refused_for_lack_of_a_root() {
    let spec = content_spec();
    let mut sources = SourceMap::new();
    let none: &[&kit_pack::discovery::OpenPack<TestExt>] = &[];
    for report in [
        load(&spec, none, &LoadOptions::default(), &mut sources).unwrap_err(),
        check(&spec, none, &LoadOptions::default(), &mut sources),
    ] {
        assert_eq!(report.errors.len(), 1);
        assert!(!report.is_ok());
        assert!(matches!(
            &*report.errors[0].kind,
            KitPackErrorKind::BadLoadOrder { index: 0, .. }
        ));
    }
    assert!(Report::default().is_ok());
}

#[test]
fn the_history_names_the_pack_that_deleted_a_row() {
    let cut = overlay(
        "cut",
        json!({}),
        &[("patches/data/items.json", r#"{"$delete": [2]}"#)],
    );
    let (result, _) = loaded(vec![cut]);
    let content = result.expect("loads");
    let table = [Seg::Doc("items".into())];
    let by = content.history().deleted_by(&table, &Key::int(2));
    assert_eq!(
        by.and_then(|p| content.writer(p)).map(|id| id.as_str()),
        Some("cut")
    );
    assert_eq!(content.history().deleted_by(&table, &Key::int(1)), None);
}

#[test]
fn conflicts_of_every_document_are_kept() {
    let first = overlay(
        "first",
        json!({}),
        &[
            ("patches/data/items.json", r#"{"1": {"price": 1}}"#),
            (
                "patches/data/dialogue/town.json",
                r#"{"hello": {"speaker": "a"}}"#,
            ),
        ],
    );
    let second = overlay(
        "second",
        json!({"load_after": ["first"]}),
        &[
            ("patches/data/items.json", r#"{"1": {"price": 2}}"#),
            (
                "patches/data/dialogue/town.json",
                r#"{"hello": {"speaker": "b"}}"#,
            ),
        ],
    );
    let (result, _) = loaded(vec![first, second]);
    let content = result.expect("intentional overrides load");
    let docs: Vec<&Seg> = content
        .conflicts()
        .iter()
        .filter_map(|c| c.path.first())
        .collect();
    assert_eq!(
        docs,
        [&Seg::Doc("dialogue".into()), &Seg::Doc("items".into())]
    );
}

#[test]
fn a_refused_conflict_is_located_in_the_later_pack() {
    let first = overlay(
        "first",
        json!({}),
        &[("patches/data/items.json", r#"{"1": {"price": 1}}"#)],
    );
    let second = overlay(
        "second",
        json!({}),
        &[("patches/data/items.json", "\n{\"1\": {\"price\": 2}}")],
    );
    let (result, sources) = loaded(vec![first, second]);
    let rendered = result.expect_err("unordered").render(&sources);
    assert!(
        rendered.contains("--> second/patches/data/items.json:2:"),
        "{rendered}"
    );
}

#[test]
fn a_reference_two_packs_wrote_is_located_in_the_last_writer() {
    let first = overlay(
        "first",
        json!({}),
        &[("patches/data/items.json", r#"{"2": {"upgrade": 9}}"#)],
    );
    let second = overlay(
        "second",
        json!({"load_after": ["first"]}),
        &[("patches/data/items.json", "\n\n{\"2\": {\"upgrade\": 8}}")],
    );
    let (result, sources) = loaded(vec![first, second]);
    let report = result.expect_err("dangling");
    assert!(matches!(
        &*report.errors[0].kind,
        KitPackErrorKind::Constraint(Violation::DanglingRef { .. })
    ));
    let rendered = report.render(&sources);
    assert!(
        rendered.contains("--> second/patches/data/items.json:3:"),
        "{rendered}"
    );
}

#[test]
fn an_engine_error_is_located_in_the_member_file_that_holds_it() {
    let edit = overlay(
        "edit",
        json!({}),
        &[
            (
                "patches/data/dialogue/inn.json",
                r#"{"rest": {"speaker": "host"}}"#,
            ),
            (
                "patches/data/dialogue/town.json",
                r#"{"hello": {"speaker": 5}}"#,
            ),
        ],
    );
    let (result, sources) = loaded(vec![edit]);
    let rendered = result.expect_err("wrong type").render(&sources);
    assert!(
        rendered.contains("--> edit/patches/data/dialogue/town.json:1:"),
        "{rendered}"
    );
}

#[test]
fn an_absent_optional_document_still_lets_references_be_checked() {
    let spec = ContentSpec::builder(pack_spec())
        .file("items", "data/items.json")
        .merged_dir("dialogue", "data/dialogue", "json")
        .optional("dialogue")
        .each_file("maps", "maps", "json")
        .lazy("maps")
        .build()
        .expect("spec");
    let root = MemorySource::new("root")
        .with("mod.json", manifest("base", "base", json!({})))
        .with(
            "data/items.json",
            r#"[{"id": 1, "name": "Herb", "price": 1, "upgrade": 7}]"#,
        );
    let (result, _) = load_set(&spec, root, Vec::new());
    let report = result.expect_err("dangling");
    assert!(matches!(
        &*report.errors[0].kind,
        KitPackErrorKind::Constraint(Violation::DanglingRef { .. })
    ));
}

#[test]
#[cfg(unix)]
fn an_inaccessible_pack_is_reported_as_incomplete_discovery() {
    use kit_pack::source::SourceErrorKind;
    use std::{fs, io::ErrorKind, os::unix::fs::PermissionsExt};
    let dir = tempfile::tempdir().unwrap();
    let pack = dir.path().join("pack");
    fs::create_dir(&pack).unwrap();
    let descriptor = pack.join("mod.json");
    fs::write(&descriptor, manifest("example", "overlay", json!({}))).unwrap();
    fs::set_permissions(&pack, fs::Permissions::from_mode(0o000)).unwrap();
    let probe = fs::metadata(&descriptor);
    let rows = discover_mods::<TestExt>(dir.path(), &[], &mut SourceMap::new()).unwrap();
    fs::set_permissions(&pack, fs::Permissions::from_mode(0o700)).unwrap();
    if probe.is_ok() {
        // A privileged reader can still open the pack.
        assert!(matches!(rows.as_slice(), [DiscoveryEntry::Pack(_)]));
    } else {
        assert!(
            matches!(rows.as_slice(), [DiscoveryEntry::Invalid { id: None, error, .. }]
            if matches!(&*error.kind, KitPackErrorKind::Source(source)
                if matches!(source.kind, SourceErrorKind::Io(ErrorKind::PermissionDenied)))),
            "{rows:?}"
        );
    }
}

#[test]
fn a_mods_path_that_is_a_file_is_an_error_not_an_empty_folder() {
    let dir = tempfile::tempdir().expect("tempdir");
    let mut sources = SourceMap::new();
    assert!(
        discover_mods::<TestExt>(&dir.path().join("none"), &[], &mut sources)
            .expect("missing is empty")
            .is_empty()
    );
    let file = dir.path().join("mods");
    std::fs::write(&file, b"x").expect("write");
    assert!(discover_mods::<TestExt>(&file, &[], &mut sources).is_err());
}

/// Issue #4 item 9: packs kept outside `mods/` are scanned in one pass,
/// in the order given, and a place that cannot be read is a row of its
/// own rather than an error that hides the rest.
#[test]
fn every_scanned_place_lands_in_one_list_in_order() {
    let dir = tempfile::tempdir().expect("tempdir");
    let pack = |at: &std::path::Path, id: &str| {
        std::fs::create_dir_all(at).expect("mkdir");
        std::fs::write(at.join("mod.json"), manifest(id, "overlay", json!({}))).expect("write");
    };
    let mods = dir.path().join("mods");
    pack(&mods.join("b-mod"), "b-mod");
    pack(&mods.join("a-mod"), "a-mod");
    std::fs::create_dir_all(mods.join("notes")).expect("mkdir");
    pack(&dir.path().join("far/kept"), "kept");
    std::fs::create_dir_all(dir.path().join("bare")).expect("mkdir");
    let file = dir.path().join("not-a-folder");
    std::fs::write(&file, b"x").expect("write");
    let places = [
        ScanPath::Pack(dir.path().join("far/kept")),
        ScanPath::Folder(mods.clone()),
        ScanPath::Pack(mods.join("a-mod")),
        ScanPath::Pack(dir.path().join("far/../far/kept")),
        ScanPath::Folder(dir.path().join("far")),
        ScanPath::Pack(dir.path().join("gone")),
        ScanPath::Folder(file.clone()),
        ScanPath::Folder(dir.path().join("no-such-folder")),
        ScanPath::Pack(dir.path().join("bare")),
        ScanPath::Pack(file.clone()),
    ];
    let mut sources = SourceMap::new();
    let rows: Vec<String> = discover::<TestExt>(&places, &[], &mut sources)
        .into_iter()
        .map(|entry| {
            let rel = |label: &str| {
                label
                    .strip_prefix(&*dir.path().to_string_lossy())
                    .map_or_else(|| label.to_owned(), str::to_owned)
            };
            match entry {
                DiscoveryEntry::Pack(p) => format!("pack {}", p.manifest.id),
                DiscoveryEntry::Invalid { label, id, .. } => {
                    format!("invalid {} {id:?}", rel(&label))
                }
                DiscoveryEntry::Ignored { label, reason } => {
                    format!("ignored {} {reason:?}", rel(&label))
                }
            }
        })
        .collect();
    assert_eq!(
        rows,
        [
            "pack kept",
            "pack a-mod",
            "pack b-mod",
            "ignored /mods/notes NoDescriptor",
            "invalid /gone None",
            "invalid /not-a-folder None",
            "invalid /bare None",
            "ignored /not-a-folder UnclaimedFile",
        ]
    );
}

/// A town document whose id-keyed `lines` table sits under a struct field.
fn town_spec() -> ContentSpec {
    let lines = TableSpec {
        name: Some("lines".into()),
        key: KeyTy::int(3),
        encoding: Encoding::KeyedArray {
            key_fields: vec!["id".into()],
            order: Order::Stable,
        },
        rows: Rows::Uniform(Ty::Struct(StructTy::of(vec![
            (
                "speaker",
                FieldDef::req(Ty::Str {
                    max_chars: 16,
                    charset: None,
                }),
            ),
            (
                "text",
                FieldDef::req(Ty::List {
                    item: Box::new(Ty::Str {
                        max_chars: 40,
                        charset: None,
                    }),
                    max_items: 8,
                }),
            ),
        ]))),
        add: true,
        delete: true,
        min_rows: 0,
        max_rows: None,
    };
    let town = StructTy::of(vec![
        (
            "name",
            FieldDef::req(Ty::Str {
                max_chars: 16,
                charset: None,
            }),
        ),
        ("lines", FieldDef::req(Ty::Table(Box::new(lines)))),
    ]);
    let pack = PackSpec {
        docs: BTreeMap::from([(
            "town".into(),
            DocSpec {
                root: Ty::Struct(town),
                floats: FloatPolicy::Disallow,
                layout: Layout::File,
                extras: Extras::Refuse,
            },
        )]),
        budgets: Vec::new(),
    };
    ContentSpec::builder(pack)
        .file("town", "data/town.json")
        .codec(Site::Rows("lines".into()), Lines)
        .build()
        .expect("spec")
}

fn town_root() -> MemorySource {
    MemorySource::new("root")
        .with("mod.json", manifest("base", "base", json!({})))
        .with(
            "data/town.json",
            r#"{"name": "Port", "lines": [{"id": 1, "speaker": "guard", "text": ["Halt."]}]}"#,
        )
}

#[derive(Debug, Deserialize, PartialEq)]
struct Line {
    speaker: String,
    text: Vec<String>,
}

#[test]
fn a_shorthand_expands_in_a_table_under_a_struct_field() {
    let say = overlay(
        "say",
        json!({}),
        &[(
            "patches/data/town.json",
            r#"{"lines": {"1": {"say": "Who|goes"}}}"#,
        )],
    );
    let (result, _) = load_set(&town_spec(), town_root(), vec![say]);
    let content = result.expect("loads");
    let rows: Vec<(Key, Line)> = content.rows("lines").expect("nested rows");
    assert_eq!(
        rows,
        [(
            Key::int(1),
            Line {
                speaker: "guard".into(),
                text: vec!["Who".into(), "goes".into()],
            }
        )]
    );
}

#[test]
fn a_shorthand_in_a_whole_row_has_no_base_to_expand_against() {
    for body in [
        r#"{"lines": {"$add": {"2": {"speaker": "cook", "say": "Soup"}}}}"#,
        r#"{"lines": {"$replace": [{"id": 1, "speaker": "cook", "say": "Soup"}]}}"#,
    ] {
        let bad = overlay("bad", json!({}), &[("patches/data/town.json", body)]);
        let (result, _) = load_set(&town_spec(), town_root(), vec![bad]);
        let report = result.expect_err(body);
        assert!(
            matches!(
                &*report.errors[0].kind,
                KitPackErrorKind::ShorthandWithoutBase { codec: "lines" }
            ),
            "{body}: {report:?}"
        );
    }
    let typo = overlay(
        "typo",
        json!({}),
        &[(
            "patches/data/town.json",
            r#"{"lines": {"1": {"sya": "x"}}}"#,
        )],
    );
    let (result, _) = load_set(&town_spec(), town_root(), vec![typo]);
    assert!(matches!(
        &*result.expect_err("unknown").errors[0].kind,
        KitPackErrorKind::Patch(PatchErrorKind::UnknownField(_))
    ));
}

#[test]
fn one_pack_naming_a_key_in_two_member_files_is_refused() {
    for (inn, town, pointer) in [
        (
            r#"{"hello": {"speaker": "b"}}"#,
            r#"{"hello": {"speaker": "a"}}"#,
            "/hello",
        ),
        (
            r#"{"hello": {"speaker": "b"}}"#,
            r#"{"$delete": ["hello"]}"#,
            "/$delete",
        ),
        (
            r#"{"bye": {"speaker": "b"}}"#,
            r#"{"$add": {"bye": {"speaker": "a", "text": ["Go."]}}}"#,
            "/$add/bye",
        ),
    ] {
        let edit = overlay(
            "edit",
            json!({}),
            &[
                ("patches/data/dialogue/inn.json", inn),
                ("patches/data/dialogue/town.json", town),
            ],
        );
        let (result, sources) = loaded(vec![edit]);
        let report = result.expect_err(town);
        assert_eq!(report.errors.len(), 1, "{town}: {report:?}");
        assert!(
            matches!(
                &*report.errors[0].kind,
                KitPackErrorKind::Patch(PatchErrorKind::DuplicateKeyAcrossFiles(other))
                    if other == "inn.json"
            ),
            "{town}: {report:?}"
        );
        assert_eq!(report.errors[0].pointer(), pointer, "{town}");
        let rendered = report.render(&sources);
        assert!(
            rendered.contains("--> edit/patches/data/dialogue/town.json:1:"),
            "{town}: {rendered}"
        );
    }
}

#[test]
#[cfg(unix)]
fn broken_links_do_not_make_a_mods_folder_look_empty() {
    use kit_pack::source::SourceErrorKind;
    use std::{fs, io::ErrorKind, os::unix::fs::symlink};

    let dir = tempfile::tempdir().unwrap();
    let link = dir.path().join("mounted");
    let target = dir.path().join("target");
    symlink(&target, &link).unwrap();
    let nested = link.join("path/to/mods");
    let mut sources = SourceMap::new();
    for path in [&link, &nested] {
        let err = discover_mods::<TestExt>(path, &[], &mut sources).expect_err("broken link");
        assert!(matches!(&*err.kind, KitPackErrorKind::Source(source)
            if matches!(source.kind, SourceErrorKind::Io(ErrorKind::NotFound))));
        let entries = discover::<TestExt>(&[ScanPath::Folder(path.clone())], &[], &mut sources);
        assert!(
            matches!(entries.as_slice(), [DiscoveryEntry::Invalid { label, id: None, .. }]
            if label == &path.display().to_string())
        );
    }
    fs::create_dir(&target).unwrap();
    assert!(
        discover_mods::<TestExt>(&nested, &[], &mut sources)
            .unwrap()
            .is_empty()
    );
}

#[test]
#[cfg(unix)]
fn optional_packs_skip_only_absent_paths_and_report_broken_links() {
    use std::{fs, os::unix::fs::symlink};
    let dir = tempfile::tempdir().unwrap();
    let target = dir.path().join("vault");
    let link = dir.path().join("mounted");
    let nested = link.join("path/to/base");
    assert_eq!(ScanPath::optional_pack(&nested), None);
    symlink(&target, &link).unwrap();
    for path in [&link, &link.join(""), &nested] {
        let place = ScanPath::optional_pack(path).expect("a broken link must be scanned");
        let entries = discover::<TestExt>(&[place], &[], &mut SourceMap::new());
        assert!(
            matches!(entries.as_slice(), [DiscoveryEntry::Invalid { id: None, label, .. }]
                if label == &path.display().to_string())
        );
    }
    fs::create_dir(&target).unwrap();
    assert_eq!(ScanPath::optional_pack(&nested), None);
    fs::create_dir_all(&nested).unwrap();
    fs::write(nested.join("mod.json"), manifest("base", "base", json!({}))).unwrap();
    let place = ScanPath::optional_pack(&nested).expect("pack restored");
    let entries = discover::<TestExt>(&[place], &[], &mut SourceMap::new());
    assert!(matches!(entries.as_slice(), [DiscoveryEntry::Pack(_)]));
}

#[test]
fn broken_explicit_pack_keeps_its_diagnostic_when_the_parent_is_also_scanned() {
    let temp = tempfile::tempdir().unwrap();
    let bare = temp.path().join("a-bare");
    let other = temp.path().join("b-bare");
    std::fs::create_dir(&bare).unwrap();
    std::fs::create_dir(&other).unwrap();
    let folder = ScanPath::Folder(temp.path().to_owned());
    let named = ScanPath::Pack(temp.path().join("b-bare/../a-bare"));
    for input in [
        vec![folder.clone(), named.clone(), named.clone()],
        vec![named.clone(), folder.clone(), named.clone()],
    ] {
        let found = discover::<TestExt>(&input, &[], &mut SourceMap::new());
        assert_eq!(found.len(), 2);
        let DiscoveryEntry::Invalid {
            id: None,
            label,
            error,
        } = &found[0]
        else {
            panic!("missing diagnostic for the explicitly selected pack")
        };
        assert_eq!(
            std::path::Path::new(label).canonicalize().unwrap(),
            bare.canonicalize().unwrap()
        );
        assert!(matches!(&*error.kind, KitPackErrorKind::MissingManifest));
        assert!(
            matches!(&found[1],DiscoveryEntry::Ignored{label,..} if label==&other.display().to_string())
        );
    }
    let folder_only = discover::<TestExt>(&[folder], &[], &mut SourceMap::new());
    assert_eq!(folder_only.len(), 2);
    assert!(
        folder_only
            .iter()
            .all(|e| matches!(e, DiscoveryEntry::Ignored { .. }))
    );
}
