//! Open families: an overlay may add a member the root does not have. The
//! first pack to supply it adds it whole; a pack ordered after it patches
//! it; a second pack adding it without ordering itself after the first is
//! an unordered conflict. Added members are validated whole at mount,
//! checked for references when they compose, listed, and reloadable. A
//! closed family refuses them.

mod support;

use kit_diag::SourceMap;
use kit_pack::constraints::Violation;
use kit_pack::content::{ContentSpec, ContentSpecError, Site};
use kit_pack::discovery::{OpenPack, open_pack};
use kit_pack::error::PatchErrorKind;
use kit_pack::loader::{Content, FileRole, LoadOptions, Reloaded, check, load};
use kit_pack::provenance::ConflictKind;
use kit_pack::report::{KitPackErrorKind, Report};
use kit_pack::saves::{PresentationPolicy, SaveCause, save_plan};
use kit_pack::source::{DirectorySource, MemorySource, PackSource, RelPath};
use serde_json::{Value, json};
use std::fs;
use std::path::Path;
use std::sync::Arc;
use support::*;

const NEW: &str = "maps/well.json";
const WELL: &str = r#"{"name": "well", "palette": 4, "tiles": [[1, 2], [3, 4]]}"#;

fn adds(id: &str, extra: Value, body: &str) -> MemorySource {
    overlay(id, extra, &[("patches/maps/well.json", body)])
}

fn mount(
    spec: &ContentSpec,
    overlays: Vec<MemorySource>,
) -> (Result<Content, Report>, Report, SourceMap) {
    let mut sources = SourceMap::new();
    let mut packs = vec![open(root_source(), &mut sources)];
    for o in overlays {
        packs.push(open(o, &mut sources));
    }
    let refs: Vec<_> = packs.iter().collect();
    let checked = check(spec, &refs, &LoadOptions::default(), &mut sources);
    let loaded = load(spec, &refs, &LoadOptions::default(), &mut sources);
    (loaded, checked, sources)
}

fn kinds(report: &Report) -> Vec<String> {
    report
        .errors
        .iter()
        .map(|e| match &*e.kind {
            KitPackErrorKind::Conflict {
                kind,
                earlier,
                later,
            } => format!(
                "{kind:?} {}>{later}",
                earlier.as_ref().map(|p| p.as_str()).unwrap_or("base")
            ),
            KitPackErrorKind::Patch(k) => format!("{k:?}"),
            KitPackErrorKind::Constraint(Violation::DanglingRef { key, .. }) => {
                format!("dangling {}", key.name())
            }
            other => format!("{other:?}"),
        })
        .collect()
}

fn map_value(content: &mut Content, sources: &mut SourceMap) -> Value {
    content.doc(NEW, sources).expect("composes");
    match content.value(NEW) {
        Some(kit_pack::compose::DocWire::File(v)) => v,
        other => panic!("{other:?}"),
    }
}

#[test]
fn an_overlay_adds_a_member_to_an_open_family() {
    let (loaded, checked, mut sources) =
        mount(&open_content_spec(), vec![adds("wells", json!({}), WELL)]);
    assert!(checked.errors.is_empty(), "{checked:?}");
    let mut content = loaded.expect("loads");
    let names: Vec<_> = content.doc_names().collect();
    assert!(
        names.contains(&(NEW, false)),
        "listed, not yet composed: {names:?}"
    );
    assert_eq!(
        map_value(&mut content, &mut sources),
        serde_json::from_str::<Value>(WELL).expect("json")
    );
    let roles: Vec<_> = content.packs[1].files.iter().map(|f| f.role).collect();
    assert_eq!(roles, [FileRole::Added]);
    let plan = save_plan(&content, &PresentationPolicy { patterns: &[] });
    assert_eq!(
        plan.affecting[0].1,
        [SaveCause::Added {
            target: RelPath::parse(NEW).expect("path"),
        }]
    );
}

#[test]
fn an_ordered_later_pack_patches_the_added_member() {
    let patch = adds(
        "tweak",
        json!({"load_after": ["wells"]}),
        r#"{"palette": 6}"#,
    );
    let (loaded, checked, mut sources) = mount(
        &open_content_spec(),
        vec![adds("wells", json!({}), WELL), patch],
    );
    assert!(checked.errors.is_empty(), "{checked:?}");
    let mut content = loaded.expect("loads");
    assert_eq!(content.packs[2].files[0].role, FileRole::Patch);
    assert_eq!(map_value(&mut content, &mut sources)["palette"], json!(6));
    let found: Vec<_> = content.conflicts().iter().map(|c| c.kind).collect();
    assert_eq!(found, [ConflictKind::IntentionalOverride]);
}

#[test]
fn two_unordered_packs_adding_one_member_conflict_at_load() {
    let other = r#"{"name": "pit", "palette": 5, "tiles": [[0]]}"#;
    let (loaded, checked, _) = mount(
        &open_content_spec(),
        vec![
            adds("wells", json!({}), WELL),
            adds("pits", json!({}), other),
        ],
    );
    let report = loaded.expect_err("refused");
    assert_eq!(kinds(&report), ["UnorderedFieldConflict wells>pits"]);
    assert_eq!(kinds(&checked), ["UnorderedFieldConflict wells>pits"]);
    // An unordered patch of another pack's addition depends on load order too.
    let (loaded, _, _) = mount(
        &open_content_spec(),
        vec![
            adds("wells", json!({}), WELL),
            adds(
                "pits",
                json!({"load_after": ["wells"]}),
                r#"{"palette": 6}"#,
            ),
            adds(
                "late",
                json!({"load_after": ["wells"]}),
                r#"{"palette": 7}"#,
            ),
        ],
    );
    assert_eq!(
        kinds(&loaded.expect_err("refused")),
        ["UnorderedFieldConflict pits>late"]
    );
}

#[test]
fn an_unordered_patch_of_an_added_member_names_the_missing_load_order() {
    // The family loaded lazily (checked at mount) and eagerly (composed).
    let eager = ContentSpec::builder(pack_spec())
        .file("items", "data/items.json")
        .merged_dir("dialogue", "data/dialogue", "json")
        .each_file("maps", "maps", "json")
        .open_family("maps")
        .extra_dir("scripts")
        .build()
        .expect("valid content spec");
    for spec in [open_content_spec(), eager] {
        let patch = adds("tweak", json!({}), "{\n  \"palette\": 6\n}");
        let (loaded, checked, sources) = mount(&spec, vec![adds("wells", json!({}), WELL), patch]);
        for report in [loaded.expect_err("refused"), checked] {
            let [error] = report.errors.as_slice() else {
                panic!("one error: {report:?}")
            };
            let KitPackErrorKind::UnorderedMemberPatch { added_by, cause } = &*error.kind else {
                panic!("a load-order hint: {error:?}")
            };
            assert_eq!(added_by.as_str(), "wells");
            assert!(
                matches!(&**cause, KitPackErrorKind::Patch(PatchErrorKind::MissingField(f)) if f == "name"),
                "{cause:?}"
            );
            assert_eq!(error.pack.as_ref().map(|p| p.as_str()), Some("tweak"));
            assert!(error.to_string().contains("load_after"), "{error}");
            assert!(
                report
                    .render(&sources)
                    .contains("tweak/patches/maps/well.json"),
                "{}",
                report.render(&sources)
            );
        }
    }
}

#[test]
fn an_identical_second_addition_is_redundant() {
    let (loaded, _, mut sources) = mount(
        &open_content_spec(),
        vec![
            adds("wells", json!({}), WELL),
            adds("twins", json!({}), WELL),
        ],
    );
    let mut content = loaded.expect("identical content does not depend on order");
    map_value(&mut content, &mut sources);
    let found: Vec<_> = content.conflicts().iter().map(|c| c.kind).collect();
    assert_eq!(found, [ConflictKind::RedundantIdenticalWrite]);
}

#[test]
fn an_added_member_is_validated_whole_at_load() {
    let cases = [
        (
            r#"{"name": "well", "palette": 4}"#,
            "MissingField(\"tiles\")",
        ),
        (
            r#"{"name": "well", "palette": 4, "tiles": [[1]], "depth": 3}"#,
            "UnknownField(\"depth\")",
        ),
        (
            r#"{"name": "well", "palette": 4, "tiles": [[1]], "shift": 1}"#,
            "ShorthandWithoutBase { codec: \"shift\" }",
        ),
    ];
    for (body, expected) in cases {
        let (loaded, _, sources) =
            mount(&open_content_spec(), vec![adds("wells", json!({}), body)]);
        let report = loaded.expect_err("refused at load");
        assert_eq!(kinds(&report), [expected], "{body}");
        let at = report.errors[0].at.as_ref().expect("located");
        assert_eq!(
            sources.file(at.file).map(|f| f.path.as_str()),
            Some("patches/maps/well.json")
        );
    }
}

#[test]
fn a_dangling_reference_from_an_added_member_fails_doc_and_check() {
    let body = r#"{"name": "well", "palette": 4, "chest": 77, "tiles": [[1]]}"#;
    let (loaded, checked, mut sources) =
        mount(&open_content_spec(), vec![adds("wells", json!({}), body)]);
    assert_eq!(kinds(&checked), ["dangling 77"]);
    let mut content = loaded.expect("lazy members are not read at load");
    for _ in 0..2 {
        let report = content.doc(NEW, &mut sources).expect_err("dangles");
        assert_eq!(kinds(&report), ["dangling 77"]);
        assert_eq!(
            report.errors[0].pack.as_ref().map(|p| p.as_str()),
            Some("wells")
        );
    }
}

#[test]
fn a_closed_family_refuses_new_members() {
    let (loaded, checked, _) = mount(&content_spec(), vec![adds("wells", json!({}), WELL)]);
    let report = loaded.expect_err("closed");
    assert!(
        matches!(&*report.errors[0].kind, KitPackErrorKind::UnknownPatchTarget { path } if path.as_str() == NEW),
        "{report:?}"
    );
    assert_eq!(report.errors.len(), 1);
    assert_eq!(checked.errors.len(), 1);
}

#[test]
fn only_a_family_can_be_opened() {
    let built = ContentSpec::builder(pack_spec())
        .file("items", "data/items.json")
        .merged_dir("dialogue", "data/dialogue", "json")
        .each_file("maps", "maps", "json")
        .codec(Site::Root("maps".into()), Shift)
        .open_family("items")
        .build();
    assert!(matches!(built, Err(ContentSpecError::NotAFamily(d)) if d == "items"));
}

fn write_tree(dir: &Path, src: &dyn PackSource) {
    for path in src.list().expect("list") {
        let full = dir.join(path.as_str());
        fs::create_dir_all(full.parent().expect("parent")).expect("mkdir");
        fs::write(full, src.read(&path).expect("read")).expect("write");
    }
}

fn open_dir(dir: &Path, sources: &mut SourceMap) -> OpenPack<TestExt> {
    open_pack(Arc::new(DirectorySource::new(dir)), sources).expect("opens")
}

#[test]
fn a_member_added_after_mount_is_picked_up_by_reload() {
    let dirs: Vec<_> = (0..2)
        .map(|_| tempfile::tempdir().expect("tempdir"))
        .collect();
    write_tree(dirs[0].path(), &root_source());
    write_tree(
        dirs[1].path(),
        &overlay("wells", json!({}), &[("scripts/w.txt", "x")]),
    );
    let run = |spec: &ContentSpec| {
        let mut sources = SourceMap::new();
        let packs: Vec<_> = dirs
            .iter()
            .map(|d| open_dir(d.path(), &mut sources))
            .collect();
        let refs: Vec<_> = packs.iter().collect();
        let content = load(spec, &refs, &LoadOptions::default(), &mut sources).expect("loads");
        (content, sources, packs[1].manifest.id.clone())
    };
    let file = dirs[1].path().join("patches/maps/well.json");
    fs::create_dir_all(file.parent().expect("parent")).expect("mkdir");
    let path = RelPath::parse("patches/maps/well.json").expect("path");

    // Closed: refused as at mount, and nothing is listed.
    let (mut closed, mut sources, wells) = run(&content_spec());
    fs::write(&file, WELL).expect("write");
    let report = closed
        .reload(&wells, &path, &mut sources)
        .expect_err("closed");
    assert!(matches!(
        &*report.errors[0].kind,
        KitPackErrorKind::UnknownPatchTarget { .. }
    ));
    fs::remove_file(&file).expect("remove");

    // Open: a broken new member leaves no trace; a valid one is pending.
    let (mut content, mut sources, wells) = run(&open_content_spec());
    fs::write(&file, r#"{"name": "well"}"#).expect("write");
    let report = content
        .reload(&wells, &path, &mut sources)
        .expect_err("incomplete");
    assert!(matches!(
        &*report.errors[0].kind,
        KitPackErrorKind::Patch(PatchErrorKind::MissingField(_))
    ));
    assert!(content.doc_names().all(|(n, _)| n != NEW));
    assert_eq!(content.packs[1].files.len(), 1);
    fs::write(&file, WELL).expect("write");
    let done = content
        .reload(&wells, &path, &mut sources)
        .expect("reloads");
    assert_eq!(done, Reloaded::Pending(NEW.into()));
    let roles: Vec<_> = content.packs[1].files.iter().map(|f| f.role).collect();
    assert_eq!(roles, [FileRole::Added, FileRole::Extra]);
    assert_eq!(map_value(&mut content, &mut sources)["name"], json!("well"));

    // Once composed, an edit recomposes it.
    fs::write(&file, WELL.replace("\"palette\": 4", "\"palette\": 5")).expect("write");
    let done = content
        .reload(&wells, &path, &mut sources)
        .expect("reloads");
    assert_eq!(done, Reloaded::Recomposed(NEW.into()));
    assert_eq!(map_value(&mut content, &mut sources)["palette"], json!(5));
}
