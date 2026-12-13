//! Independent reference-policy parity tests for `kit-watch`.
//!
//! Verifies exact parity against a full client policy (with a custom generated
//! profile filename) and strict superset compatibility over a minimal legacy
//! client policy, across path corpuses, non-UTF-8 paths, and simulated watcher
//! mutation vs non-mutation event kinds.

use std::ffi::OsStr;
use std::path::{Component, Path, PathBuf};

use kit_watch::{IGNORED_SUFFIXES, WatchFilter};

const CLIENT_PROFILE_FILE: &str = "mod_profile.json";

/// Independent reference oracle matching the full client ignore policy.
fn full_policy_ref_is_ignored(path: &Path) -> bool {
    for component in path.components() {
        if let Component::Normal(part) = component
            && matches!(
                part.to_str(),
                Some(".git" | ".vscode" | ".idea" | "__pycache__" | "target" | "node_modules")
            )
        {
            return true;
        }
    }
    let Some(name) = path.file_name().and_then(|s| s.to_str()) else {
        return false;
    };
    if name.starts_with('.')
        || name.ends_with('~')
        || (name.starts_with('#') && name.ends_with('#'))
        || name == "Thumbs.db"
        || name == "desktop.ini"
        || name == CLIENT_PROFILE_FILE
    {
        return true;
    }
    let lower = name.to_ascii_lowercase();
    lower.ends_with(".swp")
        || lower.ends_with(".swo")
        || lower.ends_with(".swn")
        || lower.ends_with(".swx")
        || lower.ends_with(".tmp")
        || lower.ends_with(".bak")
        || lower.ends_with(".part")
        || lower.ends_with(".crdownload")
        || lower.ends_with(".orig")
}

/// Independent reference oracle matching the minimal legacy client policy.
fn minimal_legacy_ref_is_ignored(path: &Path) -> bool {
    for component in path.components() {
        if let Component::Normal(part) = component
            && (part == OsStr::new(".git") || part == OsStr::new(".vscode"))
        {
            return true;
        }
    }
    let Some(name) = path.file_name().and_then(|s| s.to_str()) else {
        return false;
    };
    name.starts_with('.')
        || name.ends_with('~')
        || name.ends_with(".swp")
        || name.ends_with(".swx")
        || name.ends_with(".tmp")
        || name.ends_with(".bak")
        || name.ends_with(".part")
        || name.ends_with(".crdownload")
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum WatcherEventKind {
    Any,
    Access,
    Create,
    ModifyData,
    ModifyName,
    ModifyMetadata,
    ModifyAny,
    ModifyOther,
    Remove,
    Other,
}

fn is_mutating_event(kind: WatcherEventKind) -> bool {
    matches!(
        kind,
        WatcherEventKind::Create
            | WatcherEventKind::Remove
            | WatcherEventKind::Any
            | WatcherEventKind::ModifyData
            | WatcherEventKind::ModifyName
            | WatcherEventKind::ModifyAny
    )
}

fn ref_event_is_relevant(
    kind: WatcherEventKind,
    paths: &[PathBuf],
    ignored: fn(&Path) -> bool,
) -> bool {
    if !is_mutating_event(kind) {
        return false;
    }
    if paths.is_empty() {
        return true;
    }
    paths.iter().any(|path| !ignored(path))
}

fn corpus_paths() -> Vec<PathBuf> {
    [
        // Content paths and false-positive guards
        "mods/demo/mod.json",
        "mods/demo/patches/actors.json",
        "mods/demo/scenes/intro.script",
        "mods/demo/assets/maps/town.png",
        "packs/starter/maps/square.json",
        "packs/starter/audio/music/theme.ogg",
        "packs/starter/scripts/ridge.script",
        "packs/starter/mod.json",
        "mods/demo/target_list.json",
        "mods/demo/my_target/data.json",
        "mods/demo/git/data.json",
        "mods/demo/swp_file.json",
        "mods/demo/backup.tmp.json",
        "mods/demo/notes#1.txt",
        "mods/demo/#only_prefix.json",
        "mods/demo/only_suffix#.json",
        "mods/demo/thumbs.db",
        "mods/demo/Desktop.ini",
        "mods/demo/MOD_PROFILE.JSON",
        "mods/demo/not_mod_profile.json",
        // Structural paths
        "",
        "/",
        ".",
        "..",
        "mods/demo/.",
        "mods/demo/..",
        ".git/..",
        "mods/.git/",
        "mods/target/",
        "mods/foo.tmp/",
        // Shared ignored paths
        "mods/demo/.mod.json.swp",
        "mods/demo/.DS_Store",
        "mods/demo/.env",
        "mods/demo/actors.json~",
        "mods/demo/~",
        "mods/demo/actors.swp",
        "mods/demo/actors.swx",
        "mods/demo/actors.tmp",
        "mods/demo/actors.bak",
        "mods/demo/sprite.part",
        "mods/demo/file.crdownload",
        "mods/demo/.git/index",
        "packs/starter/.vscode/settings.json",
        ".git",
        ".vscode",
        // Full-policy additions (documented upgrades for minimal-policy clients)
        "mods/demo/.idea/workspace.xml",
        "mods/demo/__pycache__/tool.pyc",
        "mods/demo/target/debug/lib.rlib",
        "mods/demo/node_modules/pkg/index.js",
        "mods/demo/#actors.json#",
        "mods/demo/##",
        "mods/demo/#",
        "mods/demo/Thumbs.db",
        "mods/demo/desktop.ini",
        "mods/demo/actors.json.swo",
        "mods/demo/actors.json.swn",
        "mods/demo/actors.json.orig",
        "mods/demo/ACTORS.SWP",
        "mods/demo/ACTORS.TMP",
        "mods/demo/ACTORS.Bak",
        "mods/demo/ACTORS.Part",
        "mods/demo/ACTORS.CRDOWNLOAD",
        // Client-specific ignored filename
        "mods/demo/mod_profile.json",
        "mod_profile.json",
        // Unicode filenames
        "mods/demo/café.json",
        "mods/demo/café.TMP",
        "mods/demo/日本語.swp",
        "mods/demo/İ.tmp",
        "mods/demo/ß.json",
        "mods/demo/ß.BAK",
    ]
    .into_iter()
    .map(PathBuf::from)
    .collect()
}

#[test]
fn full_client_policy_matches_reference_across_entire_corpus() {
    let filter = WatchFilter::new().with_ignored_filenames(&[CLIENT_PROFILE_FILE]);
    for path in corpus_paths() {
        assert_eq!(
            filter.is_ignored_path(&path),
            full_policy_ref_is_ignored(&path),
            "full-policy parity mismatch on {path:?}"
        );
    }
}

#[test]
fn default_filter_is_strict_documented_superset_of_minimal_legacy_policy() {
    let mut upgrades = Vec::new();
    for path in corpus_paths() {
        let legacy = minimal_legacy_ref_is_ignored(&path);
        let shared = WatchFilter::DEFAULT.is_ignored_path(&path);
        assert!(
            !legacy || shared,
            "regression: legacy policy ignored {path:?}, WatchFilter::DEFAULT did not"
        );
        if shared && !legacy {
            upgrades.push(path);
        }
    }

    assert!(!WatchFilter::DEFAULT.is_ignored_path(Path::new("mods/demo/mod_profile.json")));
    assert!(!upgrades.is_empty());

    for path in &upgrades {
        let s = path.to_string_lossy();
        let documented = s.contains(".idea")
            || s.contains("__pycache__")
            || s.contains("target")
            || s.contains("node_modules")
            || s.ends_with('#')
            || s.ends_with("Thumbs.db")
            || s.ends_with("desktop.ini")
            || s.to_ascii_lowercase().ends_with(".swo")
            || s.to_ascii_lowercase().ends_with(".swn")
            || s.to_ascii_lowercase().ends_with(".orig")
            || IGNORED_SUFFIXES
                .iter()
                .any(|suf| s.to_ascii_lowercase().ends_with(suf) && !s.ends_with(suf));
        assert!(documented, "undocumented upgrade on {path:?}");
    }
}

#[cfg(unix)]
#[test]
fn non_utf8_paths_match_both_reference_policies() {
    use std::os::unix::ffi::OsStrExt;

    let full_filter = WatchFilter::new().with_ignored_filenames(&[CLIENT_PROFILE_FILE]);
    for raw in [
        &b"mods/.git/\xff\xfe"[..],
        &b"mods/a/\xff.swp"[..],
        &b"mods/\xff/data.swp"[..],
        &b"mods/\xff/mod.json"[..],
    ] {
        let path = Path::new(OsStr::from_bytes(raw));
        assert_eq!(
            full_filter.is_ignored_path(path),
            full_policy_ref_is_ignored(path),
            "full-policy non-UTF-8 mismatch on {path:?}"
        );
        assert_eq!(
            WatchFilter::DEFAULT.is_ignored_path(path),
            minimal_legacy_ref_is_ignored(path),
            "default-policy non-UTF-8 mismatch on {path:?}"
        );
    }
}

#[test]
fn mutating_and_non_mutating_event_kinds_match_reference_on_single_empty_and_rename_paths() {
    let full_filter = WatchFilter::new().with_ignored_filenames(&[CLIENT_PROFILE_FILE]);
    let all_kinds = [
        WatcherEventKind::Any,
        WatcherEventKind::Access,
        WatcherEventKind::Create,
        WatcherEventKind::ModifyData,
        WatcherEventKind::ModifyName,
        WatcherEventKind::ModifyMetadata,
        WatcherEventKind::ModifyAny,
        WatcherEventKind::ModifyOther,
        WatcherEventKind::Remove,
        WatcherEventKind::Other,
    ];
    let path_sets: &[&[&str]] = &[
        &[],
        &["mods/a/mod.json"],
        &["mods/a/mod.json.swp"],
        &["mods/a/mod.json.tmp", "mods/a/mod.json"],
        &["mods/a/mod.json", "mods/a/mod.json.bak"],
        &["mods/a/mod.json.tmp", "mods/a/.mod.json.swp"],
        &["mods/a/mod_profile.json"],
        &["mods/a/mod_profile.json.tmp", "mods/a/mod_profile.json"],
        &["mods/a/mod_profile.json", "mods/a/scenes/intro.script"],
    ];

    for &kind in &all_kinds {
        for &raw_paths in path_sets {
            let paths: Vec<PathBuf> = raw_paths.iter().map(PathBuf::from).collect();
            let expected = ref_event_is_relevant(kind, &paths, full_policy_ref_is_ignored);
            let actual = is_mutating_event(kind) && full_filter.has_relevant_paths(&paths);
            assert_eq!(actual, expected, "kind={kind:?}, paths={paths:?}");
        }
    }
}
