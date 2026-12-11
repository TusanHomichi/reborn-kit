//! The roster consumer: five roster shapes as generic constraints, a name
//! character set, a bounded nested table and the game's own rule, nested
//! tables that merge deeply, and a container format that plugs into
//! discovery. Every name and value is invented.

mod common;

use common::*;
use kit_diag::SourceMap;
use kit_pack::constraints::Violation;
use kit_pack::discovery::{DiscoveryEntry, discover_mods};
use kit_pack::error::PatchErrorKind;
use kit_pack::key::{Atom, Key};
use kit_pack::loader::{Content, load};
use kit_pack::report::{KitPackErrorKind, Report};
use kit_pack::source::{MemorySource, SourceErrorKind};
use kit_test_consumers::roster::{
    MAX_ROUTES, NAME_BUDGET, Playbook, PlaybookError, RosterExt, content_spec, load_options,
    read_playbook, write_playbook,
};
use serde_json::{Value, json};

fn root() -> MemorySource {
    MemorySource::new("root")
        .with("mod.json", manifest("league", "base", &json!({})))
        .with(
            "league/roster.json",
            json!([
                {"arm": 9, "accuracy": 15}, {"arm": 21, "accuracy": 3},
                {"speed": 27, "hands": 33}, {"speed": 3, "hands": 3}, {"speed": 93, "hands": 9},
                {"kick_power": 45}
            ])
            .to_string(),
        )
        .with(
            "league/squads/north.json",
            r#"{"north:1": {"player_name": "Ada Ames", "jersey": 12},
                "north:2": {"player_name": "Bo Bell"}}"#,
        )
        .with(
            "league/squads/south.json",
            r#"{"south:1": {"player_name": "Cy Cole"}}"#,
        )
        .with(
            "league/honors.json",
            r#"[{"pick": ["north", 1]}, {"pick": ["south", 1]}]"#,
        )
        .with(
            "league/plays.json",
            r#"{"slant": {"formation": "shotgun",
                "routes": {"x": {"depth": 5, "cut": "in"}, "y": {"depth": 12, "cut": "out"}}}}"#,
        )
}

fn run(overlays: Vec<MemorySource>) -> (Result<Content, Report>, SourceMap) {
    let mut sources = SourceMap::new();
    let mut packs = vec![open::<RosterExt>(root(), &mut sources)];
    for o in overlays {
        packs.push(open(o, &mut sources));
    }
    let refs: Vec<_> = packs.iter().collect();
    let result = load(&content_spec(), &refs, &load_options(), &mut sources);
    (result, sources)
}

fn patch(id: &str, path: &str, body: &Value) -> MemorySource {
    overlay(id, &json!({}), &[(path, &body.to_string())])
}

fn refused(overlays: Vec<MemorySource>) -> Report {
    run(overlays).0.expect_err("refused")
}

fn patch_kind(report: &Report) -> PatchErrorKind {
    match only(report) {
        KitPackErrorKind::Patch(kind) => kind.clone(),
        other => panic!("patch error expected, got {other:?}"),
    }
}

fn squad(team: &str, slot: i64) -> Key {
    Key(vec![Atom::Str(team.into()), Atom::Int(slot)])
}

#[test]
fn the_league_loads_with_composite_keys_from_a_merged_directory() {
    let (result, _) = run(Vec::new());
    let content = result.expect("loads");
    let squads: Vec<(Key, Value)> = content.rows("squads").expect("rows");
    let keys: Vec<&Key> = squads.iter().map(|(k, _)| k).collect();
    assert_eq!(
        keys,
        [&squad("north", 1), &squad("north", 2), &squad("south", 1)]
    );
    let (result, _) = run(vec![patch(
        "trade",
        "patches/league/squads/south.json",
        &json!({"$add": {"south:2": {"player_name": "Di Dunn"}}}),
    )]);
    let squads: Vec<(Key, Value)> = result.expect("loads").rows("squads").expect("rows");
    assert_eq!(squads.len(), 4);
}

#[test]
fn shape_1_the_slot_in_the_key_fixes_the_record_type() {
    let wrong = patch(
        "wrong",
        "patches/league/roster.json",
        &json!({"0": {"speed": 9}}),
    );
    assert_eq!(
        patch_kind(&refused(vec![wrong])),
        PatchErrorKind::UnknownField("speed".into())
    );
    let right = patch(
        "right",
        "patches/league/roster.json",
        &json!({"2": {"speed": 9}}),
    );
    let (result, _) = run(vec![right]);
    let roster: Vec<(Key, Value)> = result.expect("loads").rows("roster").expect("rows");
    assert_eq!(roster[2].1["speed"], 9);
}

#[test]
fn shape_2_names_share_one_byte_budget() {
    let long = "Abcdefghijklmnop";
    let adds = json!({"$add": {
        "south:2": {"player_name": long},
        "south:3": {"player_name": long},
        "south:4": {"player_name": long}
    }});
    let report = refused(vec![patch(
        "crowd",
        "patches/league/squads/south.json",
        &adds,
    )]);
    let KitPackErrorKind::Constraint(Violation::BudgetExceeded { total, max, .. }) = only(&report)
    else {
        panic!("budget expected: {report:?}")
    };
    assert_eq!(*max, NAME_BUDGET);
    assert_eq!(*total, 9 + 8 + 8 + 3 * 17);
    assert_eq!(
        report.errors[0].pack.as_ref().map(|p| p.as_str()),
        Some("crowd")
    );
}

#[test]
fn shape_3_ratings_live_on_a_closed_ladder() {
    let off = patch(
        "off",
        "patches/league/roster.json",
        &json!({"0": {"arm": 10}}),
    );
    assert!(matches!(
        patch_kind(&refused(vec![off])),
        PatchErrorKind::NotOnLadder { .. }
    ));
    let on = patch(
        "on",
        "patches/league/roster.json",
        &json!({"0": {"arm": 93}}),
    );
    run(vec![on]).0.expect("on the ladder");
}

#[test]
fn shape_4_references_are_checked_after_every_pack_applies() {
    let cut = patch(
        "cut",
        "patches/league/squads/north.json",
        &json!({"$delete": [["north", 1]]}),
    );
    let (result, sources) = run(vec![cut]);
    let report = result.expect_err("a dangling honor is refused");
    assert!(matches!(
        only(&report),
        KitPackErrorKind::Constraint(Violation::DanglingRef { deleted_by: Some(by), .. }) if by == "cut"
    ));
    assert_eq!(report.errors[0].pointer(), "/0/pick");
    assert!(
        report
            .render(&sources)
            .contains("root/league/honors.json:1:")
    );

    let rookie = patch(
        "rookie",
        "patches/league/squads/north.json",
        &json!({"$add": {"north:3": {"player_name": "Ed Eng"}}}),
    );
    let honor = overlay(
        "award",
        &json!({"load_after": ["rookie"]}),
        &[(
            "patches/league/honors.json",
            &json!({"1": {"pick": ["north", 3]}}).to_string(),
        )],
    );
    run(vec![rookie, honor])
        .0
        .expect("added by an earlier pack");
}

#[test]
fn shape_5_code_backed_fields_are_read_only() {
    let number = patch(
        "number",
        "patches/league/squads/north.json",
        &json!({"north:1": {"jersey": 7}}),
    );
    assert_eq!(
        patch_kind(&refused(vec![number])),
        PatchErrorKind::ReadOnlyField("jersey".into())
    );
}

#[test]
fn names_keep_to_the_league_s_letters() {
    let at = patch(
        "at",
        "patches/league/squads/north.json",
        &json!({"north:2": {"player_name": "Bo@Bell"}}),
    );
    assert_eq!(
        patch_kind(&refused(vec![at])),
        PatchErrorKind::OutsideCharset('@')
    );
    let spelled = patch(
        "spelled",
        "patches/league/squads/north.json",
        &json!({"north:2": {"player_name": "Bo O'Day-Ray Jr."}}),
    );
    run(vec![spelled]).0.expect("letters, spaces and . ' -");
}

#[test]
fn a_play_runs_a_bounded_number_of_routes() {
    let routes = |n: usize| {
        let adds: serde_json::Map<String, Value> = (0..n)
            .map(|i| (format!("r{i}"), json!({"depth": 1, "cut": "none"})))
            .collect();
        json!({"slant": {"routes": {"$add": adds}}})
    };
    let room = MAX_ROUTES as usize - 2;
    run(vec![patch(
        "full",
        "patches/league/plays.json",
        &routes(room),
    )])
    .0
    .expect("as many routes as a play runs");
    let (result, sources) = run(vec![patch(
        "crowded",
        "patches/league/plays.json",
        &routes(room + 1),
    )]);
    let report = result.expect_err("one route too many");
    let KitPackErrorKind::Constraint(Violation::RowCount { rows, max, .. }) = only(&report) else {
        panic!("row count expected: {report:?}")
    };
    assert_eq!((*rows, *max), (MAX_ROUTES as usize + 1, Some(MAX_ROUTES)));
    assert_eq!(report.errors[0].pointer(), "/slant/routes");
    assert_eq!(
        report.errors[0].pack.as_ref().map(|p| p.as_str()),
        Some("crowded")
    );
    assert!(
        report
            .render(&sources)
            .contains("crowded/patches/league/plays.json:1:")
    );
}

#[test]
fn the_game_s_rule_keeps_squads_on_roster_slots() {
    let add = |slot: &str| json!({"$add": {(format!("south:{slot}")): {"player_name": "Di Dunn"}}});
    run(vec![patch(
        "five",
        "patches/league/squads/south.json",
        &add("5"),
    )])
    .0
    .expect("the roster's last slot");
    let (result, sources) = run(vec![patch(
        "six",
        "patches/league/squads/south.json",
        &add("6"),
    )]);
    let report = result.expect_err("no slot 6");
    let KitPackErrorKind::Constraint(Violation::Rule { at, message }) = only(&report) else {
        panic!("rule finding expected: {report:?}")
    };
    assert_eq!(message, "the roster has no slot 6");
    assert_eq!(
        at.last(),
        Some(&kit_pack::error::Seg::Key(squad("south", 6)))
    );
    assert_eq!(
        report.errors[0].pack.as_ref().map(|p| p.as_str()),
        Some("six")
    );
    assert!(
        report
            .render(&sources)
            .contains("six/patches/league/squads/south.json:1:")
    );
}

#[test]
fn nested_play_tables_merge_deeply() {
    let edit = json!({"slant": {"routes": {"x": {"depth": 7}, "$add": {"z": {"depth": 1, "cut": "none"}}}}});
    let (result, _) = run(vec![patch("plays", "patches/league/plays.json", &edit)]);
    let plays = file_value(result.expect("loads").value("plays"));
    assert_eq!(
        plays["slant"]["routes"],
        json!({"x": {"depth": 7, "cut": "in"}, "y": {"depth": 12, "cut": "out"}, "z": {"depth": 1, "cut": "none"}})
    );
    assert_eq!(plays["slant"]["formation"], "shotgun", "siblings kept");
}

#[test]
fn a_container_format_plugs_into_discovery() {
    let dir = tempfile::tempdir().expect("tempdir");
    let manifest = manifest("league-plus", "overlay", &json!({}));
    let names = json!({"south:1": {"player_name": "Cy Cole Jr"}}).to_string();
    let bytes = write_playbook(&[
        ("mod.json", &manifest),
        ("patches/league/squads/south.json", names.as_bytes()),
    ]);
    std::fs::write(dir.path().join("league-plus.playbook"), &bytes).expect("write");
    std::fs::write(dir.path().join("broken.playbook"), "not a playbook").expect("write");
    let mut sources = SourceMap::new();
    let entries = discover_mods::<RosterExt>(dir.path(), &[&Playbook], &mut sources).expect("scan");
    assert_eq!(entries.len(), 2);
    let broken = entries.iter().find_map(|e| match e {
        DiscoveryEntry::Invalid { error, .. } => Some(error),
        _ => None,
    });
    let KitPackErrorKind::Source(source) = &*broken.expect("broken container reported").kind else {
        panic!("source error")
    };
    let SourceErrorKind::Container(inner) = &source.kind else {
        panic!("container error")
    };
    assert_eq!(
        inner.downcast_ref::<PlaybookError>(),
        Some(&PlaybookError::Header)
    );

    let pack = entries
        .into_iter()
        .find_map(|e| match e {
            DiscoveryEntry::Pack(p) => Some(p),
            _ => None,
        })
        .expect("container pack");
    let root = open::<RosterExt>(root(), &mut sources);
    let content = load(
        &content_spec(),
        &[&root, &pack],
        &load_options(),
        &mut sources,
    )
    .expect("loads");
    let squads: Vec<(Key, Value)> = content.rows("squads").expect("rows");
    assert_eq!(squads[2].1["player_name"], "Cy Cole Jr");

    for (bad, error) in [
        (
            b"playbook 1\n9 mod.json\n{}".to_vec(),
            PlaybookError::Truncated { index: 0 },
        ),
        (
            b"playbook 1\nx mod.json\n".to_vec(),
            PlaybookError::Entry { index: 0 },
        ),
        (
            b"playbook 1\n0 ../up\n".to_vec(),
            PlaybookError::Path { index: 0 },
        ),
    ] {
        assert_eq!(read_playbook("t", &bad).expect_err("refused"), error);
    }
}
