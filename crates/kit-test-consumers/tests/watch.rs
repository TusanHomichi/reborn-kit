//! Two differently shaped engines sharing `kit-watch` through its public API
//! while keeping their own watcher event-kind gating, debouncing, watched root
//! lifecycle, and client-specific filename exclusions.

use std::path::{Path, PathBuf};

use kit_watch::WatchFilter;

#[derive(Clone, Copy)]
enum SimKind {
    Access,
    Metadata,
    Create,
    ModifyData,
    ModifyName,
    Remove,
}

fn mutates_content(kind: SimKind) -> bool {
    matches!(
        kind,
        SimKind::Create | SimKind::ModifyData | SimKind::ModifyName | SimKind::Remove
    )
}

#[test]
fn debounced_mod_watcher_and_immediate_pack_watcher_share_path_filtering() {
    // Consumer 1: debounced mod-directory watcher with a generated profile file
    // exclusion (`mod_profile.json`).
    const MOD_FILTER: WatchFilter<'static> =
        WatchFilter::new().with_ignored_filenames(&["mod_profile.json"]);
    let mod_roots = [PathBuf::from("/workspace/target/dev-mods")];

    let is_mod_reload = |kind: SimKind, paths: &[&Path]| {
        mutates_content(kind) && MOD_FILTER.has_relevant_paths_under(&mod_roots, paths)
    };

    // Real content edits and removals under a `target/`-rooted mod directory trigger reload.
    assert!(is_mod_reload(
        SimKind::ModifyData,
        &[Path::new("/workspace/target/dev-mods/pack/mod.json")],
    ));
    assert!(is_mod_reload(
        SimKind::Remove,
        &[Path::new(
            "/workspace/target/dev-mods/pack/scenes/old.script"
        )],
    ));
    assert!(!is_mod_reload(
        SimKind::Remove,
        &[Path::new("/workspace/target/dev-mods/pack/mod.json.swp")],
    ));
    // Atomic save temp -> real triggers reload; temp -> generated profile does not.
    assert!(is_mod_reload(
        SimKind::ModifyName,
        &[
            Path::new("/workspace/target/dev-mods/pack/actors.json.tmp"),
            Path::new("/workspace/target/dev-mods/pack/actors.json"),
        ],
    ));
    assert!(!is_mod_reload(
        SimKind::ModifyName,
        &[
            Path::new("/workspace/target/dev-mods/pack/mod_profile.json.tmp"),
            Path::new("/workspace/target/dev-mods/pack/mod_profile.json"),
        ],
    ));
    // Non-mutating events never trigger reload even with empty or real paths.
    assert!(!is_mod_reload(SimKind::Access, &[]));
    assert!(!is_mod_reload(
        SimKind::Metadata,
        &[Path::new("/workspace/target/dev-mods/pack/mod.json")],
    ));
    // Paths escaping the watched root back into `target/` stay ignored.
    assert!(!is_mod_reload(
        SimKind::Create,
        &[Path::new(
            "/workspace/target/dev-mods/../other/unrelated.json"
        )],
    ));

    // Consumer 2: immediate pack-directory watcher using `WatchFilter::DEFAULT`
    // with no custom filename exclusions.
    let pack_roots = [PathBuf::from("/workspace/target/tmp/starter-pack")];
    let is_pack_reload = |kind: SimKind, paths: &[&Path]| {
        mutates_content(kind) && WatchFilter::DEFAULT.has_relevant_paths_under(&pack_roots, paths)
    };

    // Content edits and pathless rescans reload; editor noise and inner target/ do not.
    assert!(is_pack_reload(
        SimKind::ModifyData,
        &[Path::new(
            "/workspace/target/tmp/starter-pack/maps/room.json"
        )],
    ));
    assert!(is_pack_reload(SimKind::Create, &[]));
    assert!(!is_pack_reload(
        SimKind::ModifyData,
        &[Path::new(
            "/workspace/target/tmp/starter-pack/.vscode/settings.json"
        )],
    ));
    assert!(!is_pack_reload(
        SimKind::Create,
        &[Path::new(
            "/workspace/target/tmp/starter-pack/target/debug/scratch.bin"
        )],
    ));
    // Consumer 1's custom filename is treated as normal content by Consumer 2.
    assert!(is_pack_reload(
        SimKind::ModifyData,
        &[Path::new(
            "/workspace/target/tmp/starter-pack/mod_profile.json"
        )],
    ));
    // Sibling prefix lookalike outside the watched root stays ignored.
    assert!(!is_pack_reload(
        SimKind::ModifyData,
        &[Path::new(
            "/workspace/target/tmp/starter-pack-backup/maps/room.json"
        )],
    ));
}
