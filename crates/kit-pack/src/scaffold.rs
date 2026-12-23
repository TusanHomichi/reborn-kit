//! Authoring and scaffolding helpers shared by pack-creation tools: relative
//! POSIX path computation, schema-directory discovery, and `.vscode/settings.json`
//! schema mapping generation.

use serde_json::json;
use std::fs;
use std::path::{Component, Path, PathBuf};

/// Lexically normalizes a path by removing `.` segments and collapsing
/// `dir/..` pairs without touching the filesystem.
fn normalize_lexical(path: &Path) -> Vec<Component<'_>> {
    let mut out: Vec<Component<'_>> = Vec::new();
    for comp in path.components() {
        match comp {
            Component::CurDir => {}
            Component::ParentDir => match out.last() {
                Some(Component::Normal(_)) => {
                    out.pop();
                }
                Some(Component::RootDir) => {
                    // `/..` collapses to `/`
                }
                _ => out.push(Component::ParentDir),
            },
            other => out.push(other),
        }
    }
    out
}

fn is_rooted(comps: &[Component<'_>]) -> bool {
    matches!(
        comps.first(),
        Some(Component::Prefix(_) | Component::RootDir)
    )
}

/// Computes a relative POSIX (`/`-separated) path from directory `from` to
/// `to`.
///
/// Both paths are lexically normalized before comparison. Two relative paths
/// share the implicit working directory (`relative_posix_path("mods/demo",
/// "docs/schemas") == "../../docs/schemas"`). Returns `"."` when both paths
/// match, or `to` with forward slashes when they cannot be related (for
/// example one absolute and one relative, different drive prefixes, or an
/// unresolvable leading `..` in `from`).
#[must_use]
pub fn relative_posix_path(from: &Path, to: &Path) -> String {
    let from_comps = normalize_lexical(from);
    let to_comps = normalize_lexical(to);
    let common = from_comps
        .iter()
        .zip(&to_comps)
        .take_while(|(a, b)| a == b)
        .count();

    let both_relative = !is_rooted(&from_comps) && !is_rooted(&to_comps);
    if common == 0 && !both_relative {
        return to.to_string_lossy().replace('\\', "/");
    }
    // Cannot invert a `..` component in `from` without knowing the parent name.
    if from_comps[common..]
        .iter()
        .any(|c| matches!(c, Component::ParentDir))
    {
        return to.to_string_lossy().replace('\\', "/");
    }

    let mut segments: Vec<String> = Vec::new();
    for comp in &from_comps[common..] {
        if matches!(comp, Component::Normal(_)) {
            segments.push("..".to_owned());
        }
    }
    for comp in &to_comps[common..] {
        match comp {
            Component::Normal(part) => segments.push(part.to_string_lossy().into_owned()),
            Component::ParentDir => segments.push("..".to_owned()),
            _ => {}
        }
    }
    if segments.is_empty() {
        ".".to_owned()
    } else {
        segments.join("/")
    }
}

/// Canonicalizes `path` if it exists, or resolves each existing prefix
/// component before applying any remaining `..` or non-existent tail segments
/// so symlinks in existing ancestors are respected even before `start_dir` is
/// created on disk.
fn canonicalize_allowing_missing(path: &Path) -> Option<PathBuf> {
    if let Ok(c) = fs::canonicalize(path) {
        return Some(c);
    }
    let abs = if path.is_absolute() {
        path.to_path_buf()
    } else {
        std::env::current_dir().ok()?.join(path)
    };

    let mut resolved = PathBuf::new();
    let mut still_existing = true;
    for comp in abs.components() {
        match comp {
            Component::CurDir => {}
            Component::ParentDir => {
                if still_existing && let Ok(canon) = fs::canonicalize(&resolved) {
                    resolved = canon;
                }
                resolved.pop();
                still_existing = resolved.exists();
            }
            other => {
                resolved.push(other.as_os_str());
                if still_existing {
                    if let Ok(canon) = fs::canonicalize(&resolved) {
                        resolved = canon;
                    } else {
                        still_existing = false;
                    }
                }
            }
        }
    }
    Some(resolved)
}

/// Renders a `.vscode/settings.json` document mapping each `(schema_file,
/// file_match_glob)` pair under `schemas_rel_path`, pretty-printed with a
/// trailing newline.
#[must_use]
pub fn vscode_schema_settings<S, P>(schemas_rel_path: &str, mappings: &[(S, P)]) -> String
where
    S: AsRef<str>,
    P: AsRef<str>,
{
    let base = schemas_rel_path.trim_end_matches(['/', '\\']);
    let entries: Vec<serde_json::Value> = mappings
        .iter()
        .map(|(schema, pattern)| {
            json!({
                "fileMatch": [pattern.as_ref()],
                "url": format!("{base}/{}", schema.as_ref())
            })
        })
        .collect();
    let doc = json!({
        "json.schemas": entries
    });
    let mut out = serde_json::to_string_pretty(&doc).expect("static json serialization succeeds");
    out.push('\n');
    out
}

/// Resolves the relative POSIX path from `start_dir` to a directory containing
/// `probe_file`.
///
/// Works even when `start_dir` has not been created yet by canonicalizing its
/// nearest existing ancestor and retaining the missing tail. If `explicit` is
/// provided, it is relativized against `start_dir` when both resolve, else
/// returned with forward slashes. Otherwise ancestors of `start_dir` followed
/// by ancestors of the current working directory are searched for each path in
/// `candidate_dirs` containing `probe_file`; if none is found, `fallback` is
/// returned.
#[must_use]
pub fn resolve_schema_root(
    start_dir: &Path,
    explicit: Option<&Path>,
    candidate_dirs: &[&str],
    probe_file: &str,
    fallback: &str,
) -> String {
    let canonical_start = canonicalize_allowing_missing(start_dir);
    if let Some(dir) = explicit {
        if let (Some(from), Some(to)) = (&canonical_start, canonicalize_allowing_missing(dir)) {
            return relative_posix_path(from, &to);
        }
        return dir.to_string_lossy().replace('\\', "/");
    }

    let cwd_canonical = std::env::current_dir()
        .ok()
        .and_then(|dir| fs::canonicalize(dir).ok());

    let found = canonical_start
        .iter()
        .flat_map(|dir| dir.ancestors())
        .chain(cwd_canonical.iter().flat_map(|dir| dir.ancestors()))
        .flat_map(|ancestor| candidate_dirs.iter().map(move |sub| ancestor.join(sub)))
        .find(|candidate| candidate.join(probe_file).is_file())
        .and_then(|candidate| fs::canonicalize(candidate).ok());

    match (canonical_start, found) {
        (Some(start), Some(schemas_dir)) => relative_posix_path(&start, &schemas_dir),
        _ => fallback.to_owned(),
    }
}
