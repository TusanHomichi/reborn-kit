//! Public contract, edge cases, and property invariants for `kit-watch`.

use std::path::{Path, PathBuf};

use kit_watch::{IGNORED_DIRS, IGNORED_FILENAMES, IGNORED_SUFFIXES, WatchFilter};
use proptest::prelude::*;

#[test]
fn default_filter_ignores_every_documented_dir_filename_suffix_and_pattern() {
    assert_eq!(WatchFilter::default(), WatchFilter::DEFAULT);
    assert_eq!(WatchFilter::new(), WatchFilter::DEFAULT);

    for dir in IGNORED_DIRS {
        let nested = format!("packs/demo/{dir}/inside.json");
        let bare = format!("packs/demo/{dir}");
        let trailing = format!("packs/demo/{dir}/");
        for path in [nested.as_str(), bare.as_str(), trailing.as_str(), *dir] {
            assert!(
                WatchFilter::DEFAULT.is_ignored_path(Path::new(path)),
                "expected dir entry {path:?} to be ignored"
            );
        }
    }

    for name in IGNORED_FILENAMES {
        let nested = format!("packs/demo/{name}");
        assert!(WatchFilter::DEFAULT.is_ignored_path(Path::new(&nested)));
        assert!(WatchFilter::DEFAULT.is_ignored_path(Path::new(name)));
    }

    for suffix in IGNORED_SUFFIXES {
        let lower = format!("packs/demo/data{suffix}");
        let upper = format!("packs/demo/DATA{}", suffix.to_ascii_uppercase());
        let mixed = format!(
            "packs/demo/Data.{}{}",
            suffix[1..2].to_ascii_uppercase(),
            &suffix[2..]
        );
        for path in [lower, upper, mixed] {
            assert!(
                WatchFilter::DEFAULT.is_ignored_path(Path::new(&path)),
                "expected suffix path {path:?} to be ignored"
            );
        }
    }

    for pattern in [
        "packs/demo/.DS_Store",
        "packs/demo/.mod.json.swp",
        "packs/demo/.env",
        "packs/demo/enemies.json~",
        "packs/demo/~",
        "packs/demo/#enemies.json#",
        "packs/demo/##",
        "packs/demo/#",
        "packs/demo/foo.tmp/",
        "packs/demo/foo.tmp/.",
        "packs/demo/.hidden/.",
    ] {
        assert!(
            WatchFilter::DEFAULT.is_ignored_path(Path::new(pattern)),
            "expected pattern {pattern:?} to be ignored"
        );
    }
}

#[test]
fn false_positive_guards_and_structural_paths_stay_relevant() {
    for relevant in [
        "packs/demo/mod.json",
        "packs/demo/a",
        "packs/demo/ab",
        "packs/demo/tmp",
        "packs/demo/swp",
        "packs/demo/patches/actors.json",
        "packs/demo/scenes/intro.script",
        "packs/demo/assets/maps/town.png",
        "packs/demo/target_list.json",
        "packs/demo/my_target/data.json",
        "packs/demo/git/data.json",
        "packs/demo/swp_file.json",
        "packs/demo/backup.tmp.json",
        "packs/demo/notes#1.txt",
        "packs/demo/#only_prefix.json",
        "packs/demo/only_suffix#.json",
        "packs/demo/thumbs.db",
        "packs/demo/Desktop.ini",
        "packs/demo/.hidden_dir/mod.json",
        "packs/demo/mod_profile.json",
        "packs/demo/café.json",
        "packs/demo/ß.json",
        "",
        "/",
        ".",
        "..",
        "packs/demo/.",
        "packs/demo/..",
    ] {
        assert!(
            !WatchFilter::DEFAULT.is_ignored_path(Path::new(relevant)),
            "expected {relevant:?} not to be ignored"
        );
    }

    // Component check still runs before structural leaf fallback.
    assert!(WatchFilter::DEFAULT.is_ignored_path(Path::new(".git/..")));
    assert!(WatchFilter::DEFAULT.is_ignored_path(Path::new("packs/.git/..")));
    assert!(WatchFilter::DEFAULT.is_ignored_path(Path::new("packs/target/..")));
}

#[test]
fn client_specific_extra_filenames_match_exactly_only_when_configured() {
    const PROFILE_FILTER: WatchFilter<'static> =
        WatchFilter::new().with_ignored_filenames(&["mod_profile.json", "cache.lock"]);

    assert!(PROFILE_FILTER.is_ignored_path(Path::new("mods/a/mod_profile.json")));
    assert!(PROFILE_FILTER.is_ignored_path(Path::new("mod_profile.json")));
    assert!(PROFILE_FILTER.is_ignored_path(Path::new("mods/a/cache.lock")));

    // Default filter does not ignore client-specific filenames.
    assert!(!WatchFilter::DEFAULT.is_ignored_path(Path::new("mods/a/mod_profile.json")));
    assert!(!WatchFilter::DEFAULT.is_ignored_path(Path::new("mods/a/cache.lock")));

    // Extra filenames are exact leaf matches (case-sensitive, not substrings).
    assert!(!PROFILE_FILTER.is_ignored_path(Path::new("mods/a/MOD_PROFILE.JSON")));
    assert!(!PROFILE_FILTER.is_ignored_path(Path::new("mods/a/not_mod_profile.json")));
    assert!(!PROFILE_FILTER.is_ignored_path(Path::new("mods/mod_profile.json/real.json")));
}

#[test]
fn unicode_filenames_preserve_ascii_case_insensitive_suffix_matching() {
    for ignored in [
        "mods/a/café.TMP",
        "mods/a/日本語.swp",
        "mods/a/İ.tmp",
        "mods/a/ß.BAK",
        "mods/a/😀.CRDOWNLOAD",
    ] {
        assert!(
            WatchFilter::DEFAULT.is_ignored_path(Path::new(ignored)),
            "expected unicode ignored path {ignored:?}"
        );
    }

    for relevant in [
        "mods/a/café.json",
        "mods/a/日本語.json",
        "mods/a/İ.json",
        "mods/a/ß.json",
        "mods/a/😀.png",
        "mods/a/café",
    ] {
        assert!(
            !WatchFilter::DEFAULT.is_ignored_path(Path::new(relevant)),
            "expected unicode relevant path {relevant:?}"
        );
    }
}

#[cfg(unix)]
#[test]
fn non_utf8_os_paths_check_components_before_failing_open_on_leaf() {
    use std::ffi::OsStr;
    use std::os::unix::ffi::OsStrExt;

    let filter = WatchFilter::new().with_ignored_filenames(&["mod_profile.json"]);

    // 1. Non-UTF-8 leaf beneath an ignored directory -> ignored (component scan runs first).
    let under_git = Path::new(OsStr::from_bytes(b"mods/.git/\xff\xfe"));
    assert!(filter.is_ignored_path(under_git));
    assert!(WatchFilter::DEFAULT.is_ignored_path(under_git));

    // 2. Non-UTF-8 leaf beneath normal directory, even ending in `.swp` -> fail-open (relevant).
    let non_utf8_swp = Path::new(OsStr::from_bytes(b"mods/a/\xff.swp"));
    assert!(!filter.is_ignored_path(non_utf8_swp));
    assert!(!WatchFilter::DEFAULT.is_ignored_path(non_utf8_swp));

    // 3. Non-UTF-8 middle directory with UTF-8 ignored leaf -> ignored.
    let mid_non_utf8_swp = Path::new(OsStr::from_bytes(b"mods/\xff/data.swp"));
    assert!(filter.is_ignored_path(mid_non_utf8_swp));

    // 4. Non-UTF-8 middle directory with UTF-8 real leaf -> relevant.
    let mid_non_utf8_real = Path::new(OsStr::from_bytes(b"mods/\xff/mod.json"));
    assert!(!filter.is_ignored_path(mid_non_utf8_real));

    // 5. Root-relative filtering with non-UTF-8 ancestor and leaf beneath `target/`.
    let root = Path::new(OsStr::from_bytes(b"/repo/target/\xff/pack"));
    let real_under_root = Path::new(OsStr::from_bytes(b"/repo/target/\xff/pack/maps/room.json"));
    let non_utf8_leaf_under_root =
        Path::new(OsStr::from_bytes(b"/repo/target/\xff/pack/maps/\xfe.swp"));
    let git_non_utf8_under_root = Path::new(OsStr::from_bytes(b"/repo/target/\xff/pack/.git/\xfe"));
    let outside_root = Path::new(OsStr::from_bytes(b"/repo/target/\xff/other/room.json"));

    assert!(filter.is_ignored_path(real_under_root));
    assert!(!filter.is_ignored_under(&[root], real_under_root));
    assert!(!filter.is_ignored_under(&[root], non_utf8_leaf_under_root));
    assert!(filter.is_ignored_under(&[root], git_non_utf8_under_root));
    assert!(filter.is_ignored_under(&[root], outside_root));
}

#[test]
fn root_relative_filtering_handles_roots_beneath_target_and_nested_roots() {
    let root = PathBuf::from("/repo/target/tmp/pack");
    let roots = [root.clone()];

    let real_file = Path::new("/repo/target/tmp/pack/maps/room.json");
    let nested_target = Path::new("/repo/target/tmp/pack/target/debug/scratch.bin");
    let nested_git = Path::new("/repo/target/tmp/pack/.git/index");
    let swap_file = Path::new("/repo/target/tmp/pack/maps/room.json.swp");
    let root_itself = Path::new("/repo/target/tmp/pack");
    let root_with_dot = Path::new("/repo/target/tmp/pack/.");

    // Raw full-path check falsely ignores because of ancestor `target/`.
    assert!(WatchFilter::DEFAULT.is_ignored_path(real_file));

    // Root-relative filtering strips the watched root, keeping inner checks intact.
    assert!(!WatchFilter::DEFAULT.is_ignored_under(&roots, real_file));
    assert!(WatchFilter::DEFAULT.is_ignored_under(&roots, nested_target));
    assert!(WatchFilter::DEFAULT.is_ignored_under(&roots, nested_git));
    assert!(WatchFilter::DEFAULT.is_ignored_under(&roots, swap_file));
    assert!(!WatchFilter::DEFAULT.is_ignored_under(&roots, root_itself));
    assert!(!WatchFilter::DEFAULT.is_ignored_under(&roots, root_with_dot));

    // Trailing slash or dot on the root still strips cleanly.
    let trailing_roots = [PathBuf::from("/repo/target/tmp/pack/")];
    assert!(!WatchFilter::DEFAULT.is_ignored_under(&trailing_roots, real_file));
    let dot_roots = [PathBuf::from("/repo/target/tmp/pack/.")];
    assert!(!WatchFilter::DEFAULT.is_ignored_under(&dot_roots, real_file));

    // Relative roots beneath `target` work identically.
    let rel_roots = [PathBuf::from("target/tmp/pack")];
    assert!(
        !WatchFilter::DEFAULT.is_ignored_under(&rel_roots, Path::new("target/tmp/pack/a.json"))
    );
    assert!(
        WatchFilter::DEFAULT
            .is_ignored_under(&rel_roots, Path::new("target/tmp/pack/target/a.json"))
    );
    assert!(
        WatchFilter::DEFAULT.is_ignored_under(&rel_roots, Path::new("target/tmp/other/a.json"))
    );

    // Nested roots prefer the longest prefix regardless of slice order.
    let outer_then_inner = [
        PathBuf::from("/repo"),
        PathBuf::from("/repo/target/tmp/pack"),
    ];
    let inner_then_outer = [
        PathBuf::from("/repo/target/tmp/pack"),
        PathBuf::from("/repo"),
    ];
    assert!(!WatchFilter::DEFAULT.is_ignored_under(&outer_then_inner, real_file));
    assert!(!WatchFilter::DEFAULT.is_ignored_under(&inner_then_outer, real_file));
    assert!(WatchFilter::DEFAULT.is_ignored_under(&outer_then_inner, nested_target));
    assert!(WatchFilter::DEFAULT.is_ignored_under(&inner_then_outer, nested_target));

    // Single-component relative root `target` strips cleanly (depth 1).
    let single_target_root = [PathBuf::from("target")];
    assert!(
        !WatchFilter::DEFAULT.is_ignored_under(&single_target_root, Path::new("target/room.json"))
    );
    assert!(
        WatchFilter::DEFAULT
            .is_ignored_under(&single_target_root, Path::new("target/target/room.json"))
    );
    assert!(
        WatchFilter::DEFAULT
            .is_ignored_under(&single_target_root, Path::new("target/../other/room.json"))
    );

    // Empty roots are skipped and filesystem root `/` does not hide `target/`.
    let empty_and_slash = [PathBuf::from(""), PathBuf::from("/")];
    assert!(WatchFilter::DEFAULT.is_ignored_under(&empty_and_slash, real_file));
    assert!(!WatchFilter::DEFAULT.is_ignored_under(&[PathBuf::from("")], Path::new("mods/a.json")));
}

#[test]
fn outside_roots_and_parent_escapes_are_never_misclassified_as_stripped() {
    let roots = [PathBuf::from("/repo/target/tmp/pack")];

    // 1. Sibling directory sharing a string prefix must not match component prefix.
    let sibling_prefix = Path::new("/repo/target/tmp/pack_other/maps/room.json");
    assert!(WatchFilter::DEFAULT.is_ignored_under(&roots, sibling_prefix));

    // 2. Unrelated path beneath `target/` outside watched root keeps full-path check.
    let outside_under_target = Path::new("/repo/target/tmp/other/maps/room.json");
    assert!(WatchFilter::DEFAULT.is_ignored_under(&roots, outside_under_target));

    // 3. Escaping `..` segments must not strip the ancestor `target/`.
    for escaping in [
        "/repo/target/tmp/pack/..",
        "/repo/target/tmp/pack/../other/room.json",
        "/repo/target/tmp/pack/maps/../../other/room.json",
        "/repo/target/tmp/pack/a/b/../../../other/room.json",
    ] {
        assert!(
            WatchFilter::DEFAULT.is_ignored_under(&roots, Path::new(escaping)),
            "escaping path {escaping:?} must not strip ancestor target/"
        );
    }

    // 4. Internal `..` that stays within the watched root is still stripped.
    let internal_parent = Path::new("/repo/target/tmp/pack/maps/../data/room.json");
    let internal_parent_to_target = Path::new("/repo/target/tmp/pack/maps/../target/scratch.bin");
    assert!(!WatchFilter::DEFAULT.is_ignored_under(&roots, internal_parent));
    assert!(WatchFilter::DEFAULT.is_ignored_under(&roots, internal_parent_to_target));

    // 5. Escaping an inner root falls back to an enclosing watched root when one exists.
    let enclosing_roots = [
        PathBuf::from("/repo/target/tmp/pack"),
        PathBuf::from("/repo/target"),
    ];
    assert!(!WatchFilter::DEFAULT.is_ignored_under(
        &enclosing_roots,
        Path::new("/repo/target/tmp/pack/../other/room.json")
    ));

    // 6. Outside path NOT under any ignored dir falls back to `is_ignored_path`
    //    (e.g. canonicalized or relative-root mismatch on non-ignored trees).
    let clean_roots = [PathBuf::from("packs/sandbox")];
    assert!(!WatchFilter::DEFAULT.is_ignored_under(
        &clean_roots,
        Path::new("/workspace/packs/sandbox/maps/room.json")
    ));
    assert!(WatchFilter::DEFAULT.is_ignored_under(
        &clean_roots,
        Path::new("/workspace/packs/sandbox/maps/room.json.swp")
    ));
}

#[test]
fn path_lists_handle_empty_renames_client_exclusions_and_cross_root_moves() {
    let roots = [PathBuf::from("/repo/target/tmp/pack")];
    let profile_filter = WatchFilter::new().with_ignored_filenames(&["mod_profile.json"]);

    let real = Path::new("/repo/target/tmp/pack/maps/room.json");
    let temp = Path::new("/repo/target/tmp/pack/maps/room.json.tmp");
    let swap = Path::new("/repo/target/tmp/pack/maps/.room.json.swp");
    let git_lock = Path::new("/repo/target/tmp/pack/.git/index.lock");
    let git_index = Path::new("/repo/target/tmp/pack/.git/index");
    let profile_tmp = Path::new("/repo/target/tmp/pack/mod_profile.json.tmp");
    let profile = Path::new("/repo/target/tmp/pack/mod_profile.json");
    let outside_target = Path::new("/repo/target/tmp/staging/room.json");

    // Empty path list (pathless backend rescan) is relevant.
    let empty: [&Path; 0] = [];
    assert!(WatchFilter::DEFAULT.has_relevant_paths(empty));
    assert!(WatchFilter::DEFAULT.has_relevant_paths_under(&roots, empty));

    // Atomic save rename temp -> real and delete/backup rename real -> temp are relevant.
    assert!(WatchFilter::DEFAULT.has_relevant_paths_under(&roots, [temp, real]));
    assert!(WatchFilter::DEFAULT.has_relevant_paths_under(&roots, [real, temp]));

    // Swap-to-temp and in-`.git` renames are ignored.
    assert!(!WatchFilter::DEFAULT.has_relevant_paths_under(&roots, [swap, temp]));
    assert!(!WatchFilter::DEFAULT.has_relevant_paths_under(&roots, [git_lock, git_index]));

    // Rename between `.git` and real content is relevant in either direction.
    assert!(WatchFilter::DEFAULT.has_relevant_paths_under(&roots, [git_lock, real]));
    assert!(WatchFilter::DEFAULT.has_relevant_paths_under(&roots, [real, git_index]));

    // Atomic write of client-excluded profile file is ignored only when configured.
    assert!(!profile_filter.has_relevant_paths_under(&roots, [profile_tmp, profile]));
    assert!(WatchFilter::DEFAULT.has_relevant_paths_under(&roots, [profile_tmp, profile]));
    assert!(profile_filter.has_relevant_paths_under(&roots, [profile, real]));

    // Cross-root rename from outside `target/` staging into watched root beneath `target/`.
    assert!(WatchFilter::DEFAULT.has_relevant_paths_under(&roots, [outside_target, real]));
    assert!(!WatchFilter::DEFAULT.has_relevant_paths_under(&roots, [outside_target, temp]));
}

proptest! {
    #[test]
    fn suffix_matching_matches_to_ascii_lowercase_for_arbitrary_unicode_leaves(
        stem in "[^/\\\\.~#]{1,24}",
        suffix_idx in 0usize..9,
        upper_mask in any::<u16>(),
    ) {
        let base_suffix = IGNORED_SUFFIXES[suffix_idx];
        let mixed_suffix: String = base_suffix
            .chars()
            .enumerate()
            .map(|(i, c)| {
                if (upper_mask >> (i % 16)) & 1 == 1 {
                    c.to_ascii_uppercase()
                } else {
                    c
                }
            })
            .collect();
        let leaf = format!("{stem}{mixed_suffix}");
        let path = Path::new("mods").join(&leaf);
        let expected = leaf.to_ascii_lowercase().ends_with(base_suffix);
        prop_assert!(expected);
        prop_assert!(WatchFilter::DEFAULT.is_ignored_path(&path));
    }

    #[test]
    fn has_relevant_paths_under_equals_empty_or_any_not_ignored(
        segments in prop::collection::vec(
            prop::sample::select(vec![
                "maps/room.json",
                "maps/room.json.tmp",
                "maps/.room.json.swp",
                "target/debug/out",
                ".git/index",
                "mod_profile.json",
                "scenes/intro.script",
            ]),
            0..6,
        ),
        ignore_profile in any::<bool>(),
    ) {
        let roots = [PathBuf::from("/repo/target/tmp/pack")];
        let paths: Vec<PathBuf> = segments
            .iter()
            .map(|rel| roots[0].join(rel))
            .collect();
        let filter = if ignore_profile {
            WatchFilter::new().with_ignored_filenames(&["mod_profile.json"])
        } else {
            WatchFilter::DEFAULT
        };
        let expected = paths.is_empty()
            || paths.iter().any(|p| !filter.is_ignored_under(&roots, p));
        prop_assert_eq!(filter.has_relevant_paths_under(&roots, &paths), expected);
    }

    #[test]
    fn extra_ignored_filenames_are_monotonic_and_root_order_invariant(
        rel in prop::sample::select(vec![
            "maps/room.json",
            "maps/room.json.bak",
            "target/a.bin",
            "mod_profile.json",
            "../other/room.json",
            "maps/../data/room.json",
        ]),
    ) {
        let roots_a = [
            PathBuf::from("/repo"),
            PathBuf::from("/repo/target"),
            PathBuf::from("/repo/target/tmp/pack"),
        ];
        let roots_b = [
            PathBuf::from("/repo/target/tmp/pack"),
            PathBuf::from("/repo"),
            PathBuf::from("/repo/target"),
        ];
        let path = PathBuf::from("/repo/target/tmp/pack").join(rel);
        let strict = WatchFilter::new().with_ignored_filenames(&["mod_profile.json"]);

        let default_a = WatchFilter::DEFAULT.is_ignored_under(&roots_a, &path);
        let default_b = WatchFilter::DEFAULT.is_ignored_under(&roots_b, &path);
        let strict_a = strict.is_ignored_under(&roots_a, &path);
        let strict_b = strict.is_ignored_under(&roots_b, &path);

        prop_assert_eq!(default_a, default_b);
        prop_assert_eq!(strict_a, strict_b);
        prop_assert!(!default_a || strict_a);
    }
}
