//! Dependency-free hot-reload path and path-list filtering.
//!
//! Each engine keeps its own filesystem watcher lifecycle, mutating event-kind
//! classification, activation gates, debouncing, reload execution, and any
//! client-specific ignored filenames. This crate provides only the pure path
//! and path-list decisions shared across engines, with zero I/O and no
//! external dependencies.

#![forbid(unsafe_code)]

use std::path::{Component, Path};

/// Directory components ignored anywhere inside an inspected path.
pub const IGNORED_DIRS: &[&str] = &[
    ".git",
    ".vscode",
    ".idea",
    "__pycache__",
    "target",
    "node_modules",
];

/// OS metadata filenames ignored by exact leaf-name match.
pub const IGNORED_FILENAMES: &[&str] = &["Thumbs.db", "desktop.ini"];

/// Editor swap, temporary, partial-download, and backup filename suffixes
/// matched ASCII case-insensitively.
pub const IGNORED_SUFFIXES: &[&str] = &[
    ".swp",
    ".swo",
    ".swn",
    ".swx",
    ".tmp",
    ".bak",
    ".part",
    ".crdownload",
    ".orig",
];

/// Configurable filter deciding whether hot-reload paths represent editor,
/// VCS, build, or metadata noise rather than pack content changes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct WatchFilter<'a> {
    extra_ignored_filenames: &'a [&'a str],
}

impl Default for WatchFilter<'_> {
    fn default() -> Self {
        Self::DEFAULT
    }
}

impl<'a> WatchFilter<'a> {
    /// Default filter with no client-specific extra ignored filenames.
    pub const DEFAULT: Self = Self {
        extra_ignored_filenames: &[],
    };

    /// Creates a filter using the default shared ignore rules.
    #[must_use]
    pub const fn new() -> Self {
        Self::DEFAULT
    }

    /// Configures exact leaf filenames to ignore in addition to
    /// [`IGNORED_FILENAMES`].
    #[must_use]
    pub const fn with_ignored_filenames(mut self, names: &'a [&'a str]) -> Self {
        self.extra_ignored_filenames = names;
        self
    }

    /// Returns `true` when `path` should be ignored by hot reload.
    ///
    /// Evaluation order:
    /// 1. Any normal path component in [`IGNORED_DIRS`] returns `true` before
    ///    inspecting the leaf name (so `.git/<non-utf8>` is ignored).
    /// 2. Missing or non-UTF-8 leaf names fail open and return `false` so
    ///    unrepresentable paths never silently drop reloads.
    /// 3. Hidden dotfiles (`.foo`), tilde backups (`foo~`), Emacs autosaves
    ///    (`#foo#`), exact matches in [`IGNORED_FILENAMES`], and caller
    ///    `with_ignored_filenames` entries return `true`.
    /// 4. Any ASCII case-insensitive suffix in [`IGNORED_SUFFIXES`] returns
    ///    `true` without heap allocation.
    #[must_use]
    pub fn is_ignored_path(&self, path: &Path) -> bool {
        for component in path.components() {
            if let Component::Normal(part) = component
                && let Some(part_str) = part.to_str()
                && IGNORED_DIRS.contains(&part_str)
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
            || IGNORED_FILENAMES.contains(&name)
            || self.extra_ignored_filenames.contains(&name)
        {
            return true;
        }
        IGNORED_SUFFIXES
            .iter()
            .any(|suffix| ends_with_ignore_ascii_case(name, suffix))
    }

    /// Strips the longest matching watched root prefix from `path` before
    /// applying [`Self::is_ignored_path`].
    ///
    /// This avoids false ignores when a watched pack lives beneath an ignored
    /// ancestor directory such as `/repo/target/tmp/pack`. A root prefix match
    /// is accepted only when the relative path stays within the root.
    /// Use the same spelling of a root for registration and filtering.
    /// The comparison is lexical. If no root matches, the entire path
    /// is checked, including any ignored directory above the pack.
    #[must_use]
    pub fn is_ignored_under<R: AsRef<Path>>(&self, roots: &[R], path: &Path) -> bool {
        self.is_ignored_path(effective_path(roots, path))
    }

    /// Returns `true` when an already-confirmed mutating filesystem event
    /// carries no paths (pathless backend rescan/any notification) or carries
    /// at least one non-ignored path.
    ///
    /// Callers must check event kind (create, remove, data/name modify, or
    /// generic any) before calling this method; non-mutating events such as
    /// access or metadata updates should be rejected regardless of `paths`.
    #[must_use]
    pub fn has_relevant_paths<I, P>(&self, paths: I) -> bool
    where
        I: IntoIterator<Item = P>,
        P: AsRef<Path>,
    {
        self.has_relevant_paths_under::<&Path, _, _>(&[], paths)
    }

    /// Same as [`Self::has_relevant_paths`], stripping the longest matching
    /// watched root prefix from each path via [`Self::is_ignored_under`].
    #[must_use]
    pub fn has_relevant_paths_under<R, I, P>(&self, roots: &[R], paths: I) -> bool
    where
        R: AsRef<Path>,
        I: IntoIterator<Item = P>,
        P: AsRef<Path>,
    {
        let mut any_path = false;
        for path in paths {
            any_path = true;
            if !self.is_ignored_under(roots, path.as_ref()) {
                return true;
            }
        }
        !any_path
    }
}

fn ends_with_ignore_ascii_case(name: &str, suffix: &str) -> bool {
    debug_assert!(suffix.is_ascii());
    name.len()
        .checked_sub(suffix.len())
        .is_some_and(|start| name.as_bytes()[start..].eq_ignore_ascii_case(suffix.as_bytes()))
}

fn effective_path<'p, R: AsRef<Path>>(roots: &[R], path: &'p Path) -> &'p Path {
    let mut best_depth = 0usize;
    let mut best = path;
    for root in roots {
        let root_path = root.as_ref();
        if let Ok(rel) = path.strip_prefix(root_path)
            && stays_within_root(rel)
        {
            let depth = root_path.components().count();
            if depth > best_depth {
                best_depth = depth;
                best = rel;
            }
        }
    }
    best
}

fn stays_within_root(rel: &Path) -> bool {
    let mut depth = 0usize;
    for component in rel.components() {
        match component {
            Component::Normal(_) => depth += 1,
            Component::CurDir => {}
            Component::ParentDir => match depth.checked_sub(1) {
                Some(parent_depth) => depth = parent_depth,
                None => return false,
            },
            Component::RootDir | Component::Prefix(_) => return false,
        }
    }
    true
}
