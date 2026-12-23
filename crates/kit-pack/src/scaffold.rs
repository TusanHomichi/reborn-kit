//! Authoring and scaffolding helpers shared by pack-creation tools: relative
//! POSIX path computation, schema-directory discovery, and `.vscode/settings.json`
//! schema mapping generation.

use serde_json::json;
use std::fs;
use std::path::{Component, Path};

/// Computes a relative POSIX (`/`-separated) path from directory `from` to
/// `to`. Returns `"."` when both paths match, or `to` with forward slashes
/// when they share no common prefix.
#[must_use]
pub fn relative_posix_path(from: &Path, to: &Path) -> String {
    let from_comps: Vec<_> = from.components().collect();
    let to_comps: Vec<_> = to.components().collect();
    let common = from_comps
        .iter()
        .zip(&to_comps)
        .take_while(|(a, b)| a == b)
        .count();
    if common == 0 {
        return to.to_string_lossy().replace('\\', "/");
    }

    let mut segments: Vec<String> = Vec::new();
    for comp in &from_comps[common..] {
        if matches!(comp, Component::Normal(_)) {
            segments.push("..".to_owned());
        }
    }
    for comp in &to_comps[common..] {
        if let Component::Normal(part) = comp {
            segments.push(part.to_string_lossy().into_owned());
        }
    }
    if segments.is_empty() {
        ".".to_owned()
    } else {
        segments.join("/")
    }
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
/// If `explicit` is provided, it is relativized against `start_dir` when both
/// canonicalize, else returned with forward slashes. Otherwise ancestors of
/// `start_dir` followed by ancestors of the current working directory are
/// searched for each path in `candidate_dirs` containing `probe_file`; if none
/// is found, `fallback` is returned.
#[must_use]
pub fn resolve_schema_root(
    start_dir: &Path,
    explicit: Option<&Path>,
    candidate_dirs: &[&str],
    probe_file: &str,
    fallback: &str,
) -> String {
    let canonical_start = fs::canonicalize(start_dir).ok();
    if let Some(dir) = explicit {
        if let (Some(from), Ok(to)) = (&canonical_start, fs::canonicalize(dir)) {
            return relative_posix_path(from, &to);
        }
        return dir.to_string_lossy().replace('\\', "/");
    }

    let Some(canonical_start) = canonical_start else {
        return fallback.to_owned();
    };
    let cwd_canonical = std::env::current_dir()
        .ok()
        .and_then(|dir| fs::canonicalize(dir).ok());

    let found = canonical_start
        .ancestors()
        .chain(cwd_canonical.iter().flat_map(|dir| dir.ancestors()))
        .flat_map(|ancestor| candidate_dirs.iter().map(move |sub| ancestor.join(sub)))
        .find(|candidate| candidate.join(probe_file).is_file())
        .and_then(|candidate| fs::canonicalize(candidate).ok());

    match found {
        Some(schemas_dir) => relative_posix_path(&canonical_start, &schemas_dir),
        None => fallback.to_owned(),
    }
}
