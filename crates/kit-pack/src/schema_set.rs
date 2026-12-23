//! Open collection of generated `*.schema.json` files with deterministic
//! pretty rendering, symlink-safe writes with post-write stale pruning, and
//! freshness checks.

use crate::content::ContentSpec;
use crate::manifest::GameExt;
use crate::schema::{manifest_schema, patch_schema, value_schema};
use crate::source::RelPath;
use crate::ty::PackSpec;
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};

/// Pretty-prints `schema` with a trailing newline for committed schema files.
#[must_use]
pub fn render_schema(schema: &Value) -> String {
    let mut text = serde_json::to_string_pretty(schema).expect("JSON values serialize");
    text.push('\n');
    text
}

/// Error returned when bulk schema insertion detects a duplicate target path.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SchemaSetError {
    /// Two generated schemas resolved to the same relative file path.
    Collision(String),
}

impl fmt::Display for SchemaSetError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Collision(p) => write!(f, "duplicate schema path `{p}`"),
        }
    }
}

impl std::error::Error for SchemaSetError {}

/// One discrepancy found by [`SchemaSet::check`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SchemaCheckIssue {
    /// Expected schema file is missing on disk.
    Missing(String),
    /// Existing schema file contents differ from the generated schema.
    OutOfDate(String),
    /// An extra `*.schema.json` file exists under the directory that no entry
    /// in the set owns.
    Stale(String),
    /// An invalid relative path was inserted into the set, a symlink was
    /// encountered beneath the schema directory, or an I/O error occurred.
    Io {
        /// Relative path or directory description.
        path: String,
        /// Error message.
        detail: String,
    },
}

impl fmt::Display for SchemaCheckIssue {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Missing(p) => write!(f, "missing schema `{p}`"),
            Self::OutOfDate(p) => write!(f, "out-of-date schema `{p}`"),
            Self::Stale(p) => write!(f, "stale schema `{p}` no type owns"),
            Self::Io { path, detail } => write!(f, "schema `{path}`: {detail}"),
        }
    }
}

/// Open map of relative schema file paths (`"mod.schema.json"`,
/// `"patches/items.patch.schema.json"`, …) to Draft 2020-12 JSON Schemas.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct SchemaSet {
    entries: BTreeMap<String, Value>,
}

impl SchemaSet {
    /// Creates an empty schema set.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Inserts or replaces one schema file at `rel_path` (POSIX relative path
    /// within the target directory).
    pub fn insert(&mut self, rel_path: impl Into<String>, schema: Value) -> &mut Self {
        self.entries.insert(rel_path.into(), schema);
        self
    }

    /// Inserts one schema file at `rel_path`, failing if that path is already
    /// present in `self`.
    ///
    /// # Errors
    ///
    /// Returns [`SchemaSetError::Collision`] when `rel_path` already exists in
    /// the set.
    pub fn try_insert(
        &mut self,
        rel_path: impl Into<String>,
        schema: Value,
    ) -> Result<&mut Self, SchemaSetError> {
        let key = rel_path.into();
        if self.entries.contains_key(&key) {
            return Err(SchemaSetError::Collision(key));
        }
        self.entries.insert(key, schema);
        Ok(self)
    }

    /// Inserts [`manifest_schema::<Ext>()`] at `rel_path` (typically
    /// `"mod.schema.json"`).
    pub fn insert_manifest<Ext: GameExt>(&mut self, rel_path: impl Into<String>) -> &mut Self {
        self.insert(rel_path, manifest_schema::<Ext>())
    }

    /// Inserts `<doc>.schema.json` and `<doc>.patch.schema.json` for every
    /// document in `spec`.
    ///
    /// # Errors
    ///
    /// Returns [`SchemaSetError::Collision`] if two documents map to the same
    /// file path (for example `"items"` and `"items.patch"`), leaving `self`
    /// unchanged.
    pub fn insert_pack_docs(
        &mut self,
        spec: &PackSpec,
        caps: &BTreeSet<String>,
    ) -> Result<&mut Self, SchemaSetError> {
        let mut staged = Vec::with_capacity(spec.docs.len() * 2);
        let mut batch_keys = BTreeSet::new();
        for (name, doc) in &spec.docs {
            let val_path = format!("{name}.schema.json");
            if self.entries.contains_key(&val_path) || !batch_keys.insert(val_path.clone()) {
                return Err(SchemaSetError::Collision(val_path));
            }
            staged.push((val_path, value_schema(doc)));

            let patch_path = format!("{name}.patch.schema.json");
            if self.entries.contains_key(&patch_path) || !batch_keys.insert(patch_path.clone()) {
                return Err(SchemaSetError::Collision(patch_path));
            }
            staged.push((patch_path, patch_schema(doc, caps)));
        }
        for (k, v) in staged {
            self.entries.insert(k, v);
        }
        Ok(self)
    }

    /// Inserts codec-aware patch schemas from `spec`, mapping each document
    /// name to its target relative path via `path_for_doc`.
    ///
    /// # Errors
    ///
    /// Returns [`SchemaSetError::Collision`] if any generated path collides
    /// with an existing or sibling entry, leaving `self` unchanged.
    pub fn insert_content_patches(
        &mut self,
        spec: &ContentSpec,
        caps: &BTreeSet<String>,
        mut path_for_doc: impl FnMut(&str) -> String,
    ) -> Result<&mut Self, SchemaSetError> {
        let mut staged = Vec::with_capacity(spec.pack.docs.len());
        let mut batch_keys = BTreeSet::new();
        for name in spec.pack.docs.keys() {
            if let Some(schema) = spec.patch_schema(name, caps) {
                let path = path_for_doc(name);
                if self.entries.contains_key(&path) || !batch_keys.insert(path.clone()) {
                    return Err(SchemaSetError::Collision(path));
                }
                staged.push((path, schema));
            }
        }
        for (k, v) in staged {
            self.entries.insert(k, v);
        }
        Ok(self)
    }

    /// The raw schema map by relative path.
    #[must_use]
    pub fn entries(&self) -> &BTreeMap<String, Value> {
        &self.entries
    }

    /// Renders every entry with [`render_schema`].
    #[must_use]
    pub fn render(&self) -> BTreeMap<String, String> {
        self.entries
            .iter()
            .map(|(k, v)| (k.clone(), render_schema(v)))
            .collect()
    }

    /// Writes every schema under `dir` and removes any stale `*.schema.json`
    /// file beneath `dir` after every write succeeds. Returns the sorted
    /// relative paths written.
    ///
    /// Every entry key is validated with [`RelPath::parse`] and every
    /// directory/file component beneath `dir` (including hidden directories)
    /// is checked with `symlink_metadata` so symlinks and traversal segments
    /// cannot escape `dir`.
    ///
    /// # Errors
    ///
    /// Returns an `io::Error` if any key is invalid, if any symlink is found
    /// beneath `dir`, or if a directory/file operation fails.
    pub fn write(&self, dir: &Path) -> io::Result<Vec<String>> {
        let validated = self.validated_rendered()?;
        // Strip trailing `/` and `/.` so `symlink_metadata` inspects the
        // directory entry itself rather than following a symlinked root.
        let clean_dir = clean_root_path(dir);
        if let Ok(meta) = fs::symlink_metadata(&clean_dir) {
            if meta.file_type().is_symlink() {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    format!("schema directory `{}` is a symlink", dir.display()),
                ));
            }
            if !meta.is_dir() {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    format!("schema directory `{}` is not a directory", dir.display()),
                ));
            }
        }
        for rel in validated.keys() {
            ensure_safe_target(&clean_dir, rel)?;
        }
        let existing = existing_schemas(&clean_dir)?;

        fs::create_dir_all(&clean_dir)?;
        for (rel, body) in &validated {
            ensure_safe_target(&clean_dir, rel)?;
            let target = clean_dir.join(rel);
            if let Some(parent) = target.parent() {
                fs::create_dir_all(parent)?;
                ensure_safe_target(&clean_dir, rel)?;
            }
            fs::write(&target, body)?;
        }

        // Prune stale schemas only after every write succeeded, preserving
        // case-only renames on case-insensitive filesystems.
        let expected_keys: BTreeSet<&str> = validated.keys().map(String::as_str).collect();
        for stale in existing {
            if expected_keys.contains(stale.as_str()) {
                continue;
            }
            ensure_no_symlink_components(&clean_dir, &stale)?;
            let stale_path = clean_dir.join(&stale);
            if let Some(new_key) = validated
                .keys()
                .find(|k| k.to_lowercase() == stale.to_lowercase())
            {
                let new_path = clean_dir.join(new_key);
                if same_file_entry(&stale_path, &new_path) {
                    let _ = fs::rename(&stale_path, &new_path);
                    continue;
                }
            }
            fs::remove_file(&stale_path)?;
        }
        Ok(validated.into_keys().collect())
    }

    /// Checks that `dir` holds exactly the rendered schemas in `self` with no
    /// missing, out-of-date, or stale `*.schema.json` files and no symlinks
    /// beneath `dir`.
    ///
    /// # Errors
    ///
    /// Returns every discrepancy found, in deterministic sorted order.
    pub fn check(&self, dir: &Path) -> Result<(), Vec<SchemaCheckIssue>> {
        let validated = match self.validated_rendered() {
            Ok(map) => map,
            Err(e) => {
                return Err(vec![SchemaCheckIssue::Io {
                    path: dir.display().to_string(),
                    detail: e.to_string(),
                }]);
            }
        };
        let clean_dir = clean_root_path(dir);
        if let Ok(meta) = fs::symlink_metadata(&clean_dir) {
            if meta.file_type().is_symlink() {
                return Err(vec![SchemaCheckIssue::Io {
                    path: dir.display().to_string(),
                    detail: "schema directory is a symlink".to_owned(),
                }]);
            }
            if !meta.is_dir() {
                return Err(vec![SchemaCheckIssue::Io {
                    path: dir.display().to_string(),
                    detail: "schema directory is not a directory".to_owned(),
                }]);
            }
        }
        let found = match existing_schemas(&clean_dir) {
            Ok(set) => set,
            Err(e) => {
                return Err(vec![SchemaCheckIssue::Io {
                    path: dir.display().to_string(),
                    detail: e.to_string(),
                }]);
            }
        };
        let mut issues = Vec::new();
        for (rel, body) in &validated {
            if let Err(e) = ensure_safe_target(&clean_dir, rel) {
                issues.push(SchemaCheckIssue::Io {
                    path: rel.clone(),
                    detail: e.to_string(),
                });
                continue;
            }
            match fs::read_to_string(clean_dir.join(rel)) {
                Ok(actual) if actual == *body => {}
                Ok(_) => issues.push(SchemaCheckIssue::OutOfDate(rel.clone())),
                Err(e) if e.kind() == io::ErrorKind::NotFound => {
                    issues.push(SchemaCheckIssue::Missing(rel.clone()));
                }
                Err(e) => issues.push(SchemaCheckIssue::Io {
                    path: rel.clone(),
                    detail: e.to_string(),
                }),
            }
        }
        for rel in found.iter().filter(|rel| !validated.contains_key(*rel)) {
            issues.push(SchemaCheckIssue::Stale(rel.clone()));
        }
        if issues.is_empty() {
            Ok(())
        } else {
            Err(issues)
        }
    }

    fn validated_rendered(&self) -> io::Result<BTreeMap<String, String>> {
        let mut out = BTreeMap::new();
        for (key, value) in &self.entries {
            let rel = RelPath::parse(key).map_err(|e| {
                io::Error::new(
                    io::ErrorKind::InvalidInput,
                    format!("invalid schema path `{key}`: {e:?}"),
                )
            })?;
            let normalized = rel.as_str().to_owned();
            if out.contains_key(&normalized) {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    format!("duplicate normalized schema path `{normalized}`"),
                ));
            }
            out.insert(normalized, render_schema(value));
        }
        Ok(out)
    }
}

/// Strips trailing separators and `/.` so `symlink_metadata` inspects a
/// symlinked root directory itself rather than following it.
fn clean_root_path(dir: &Path) -> PathBuf {
    let cleaned: PathBuf = dir.components().collect();
    if cleaned.as_os_str().is_empty() {
        dir.to_path_buf()
    } else {
        cleaned
    }
}

/// Checks whether two paths refer to the same underlying file entry (used to
/// avoid deleting freshly written files during case-only renames on
/// case-insensitive filesystems).
fn same_file_entry(a: &Path, b: &Path) -> bool {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        match (fs::symlink_metadata(a), fs::symlink_metadata(b)) {
            (Ok(ma), Ok(mb)) => ma.dev() == mb.dev() && ma.ino() == mb.ino(),
            _ => false,
        }
    }
    #[cfg(not(unix))]
    {
        match (fs::canonicalize(a), fs::canonicalize(b)) {
            (Ok(ca), Ok(cb)) => ca == cb,
            _ => true,
        }
    }
}

/// Checks every path component of `rel` beneath `root` without following
/// symlinks, and rejects any existing non-regular destination file (directory,
/// FIFO, socket, device) so opening it can never hang or clobber a directory.
fn ensure_safe_target(root: &Path, rel: &str) -> io::Result<()> {
    ensure_no_symlink_components(root, rel)?;
    let target = root.join(rel);
    match fs::symlink_metadata(&target) {
        Ok(meta) if !meta.file_type().is_file() => Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("schema target `{rel}` is not a regular file"),
        )),
        Ok(_) => Ok(()),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(e),
    }
}

/// Checks every path component of `rel` beneath `root` without following
/// symlinks. Non-existent trailing components are allowed (they will be
/// created by `write` or reported missing by `check`).
fn ensure_no_symlink_components(root: &Path, rel: &str) -> io::Result<()> {
    let mut cur = PathBuf::from(root);
    for seg in rel.split('/') {
        cur.push(seg);
        match fs::symlink_metadata(&cur) {
            Ok(meta) if meta.file_type().is_symlink() => {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    format!("symlink component at `{rel}` is not allowed"),
                ));
            }
            Ok(_) => {}
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(()),
            Err(e) => return Err(e),
        }
    }
    Ok(())
}

/// Recursively collects every `*.schema.json` file beneath `dir` (including
/// hidden directories), refusing any symlink encountered anywhere in the tree.
fn existing_schemas(dir: &Path) -> io::Result<BTreeSet<String>> {
    if !dir.exists() {
        return Ok(BTreeSet::new());
    }
    let mut out = BTreeSet::new();
    walk_schemas(dir, &mut Vec::new(), &mut out)?;
    Ok(out)
}

fn walk_schemas(
    dir: &Path,
    prefix: &mut Vec<String>,
    out: &mut BTreeSet<String>,
) -> io::Result<()> {
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        let file_type = entry.file_type()?;
        let name = entry.file_name();
        let name_str = name.to_string_lossy().into_owned();
        if file_type.is_symlink() {
            let rel = if prefix.is_empty() {
                name_str
            } else {
                format!("{}/{name_str}", prefix.join("/"))
            };
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                format!("symlink `{rel}` under schema directory is not allowed"),
            ));
        }
        if file_type.is_dir() {
            prefix.push(name_str);
            walk_schemas(&entry.path(), prefix, out)?;
            prefix.pop();
        } else if file_type.is_file() && name_str.ends_with(".schema.json") {
            let rel = if prefix.is_empty() {
                name_str
            } else {
                format!("{}/{name_str}", prefix.join("/"))
            };
            out.insert(rel);
        }
    }
    Ok(())
}
