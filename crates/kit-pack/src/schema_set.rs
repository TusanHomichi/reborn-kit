//! Open collection of generated `*.schema.json` files with deterministic
//! pretty rendering, atomic stale-file pruning on write, and freshness checks.

use crate::content::ContentSpec;
use crate::manifest::GameExt;
use crate::schema::{manifest_schema, patch_schema, value_schema};
use crate::source::{DirectorySource, PackSource, RelPath};
use crate::ty::PackSpec;
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::fs;
use std::io;
use std::path::Path;

/// Pretty-prints `schema` with a trailing newline for committed schema files.
#[must_use]
pub fn render_schema(schema: &Value) -> String {
    let mut text = serde_json::to_string_pretty(schema).expect("JSON values serialize");
    text.push('\n');
    text
}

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
    /// An invalid relative path was inserted into the set or an I/O error
    /// occurred while scanning or reading the directory.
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

    /// Inserts [`manifest_schema::<Ext>()`] at `rel_path` (typically
    /// `"mod.schema.json"`).
    pub fn insert_manifest<Ext: GameExt>(&mut self, rel_path: impl Into<String>) -> &mut Self {
        self.insert(rel_path, manifest_schema::<Ext>())
    }

    /// Inserts `<doc>.schema.json` and `<doc>.patch.schema.json` for every
    /// document in `spec`.
    pub fn insert_pack_docs(&mut self, spec: &PackSpec, caps: &BTreeSet<String>) -> &mut Self {
        for (name, doc) in &spec.docs {
            self.insert(format!("{name}.schema.json"), value_schema(doc));
            self.insert(format!("{name}.patch.schema.json"), patch_schema(doc, caps));
        }
        self
    }

    /// Inserts codec-aware patch schemas from `spec`, mapping each document
    /// name to its target relative path via `path_for_doc`.
    pub fn insert_content_patches(
        &mut self,
        spec: &ContentSpec,
        caps: &BTreeSet<String>,
        mut path_for_doc: impl FnMut(&str) -> String,
    ) -> &mut Self {
        for name in spec.pack.docs.keys() {
            if let Some(schema) = spec.patch_schema(name, caps) {
                self.insert(path_for_doc(name), schema);
            }
        }
        self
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
    /// file beneath `dir` that is not in `self`. Returns the sorted relative
    /// paths written.
    ///
    /// Every entry key is validated with [`RelPath::parse`] before touching the
    /// filesystem so traversal segments (`..`, absolute paths) are refused.
    ///
    /// # Errors
    ///
    /// Returns an `io::Error` if any key is not a safe relative path or if a
    /// directory/file operation fails.
    pub fn write(&self, dir: &Path) -> io::Result<Vec<String>> {
        let validated = self.validated_rendered()?;
        fs::create_dir_all(dir)?;
        let expected_keys: BTreeSet<&str> = validated.keys().map(String::as_str).collect();
        for stale in existing_schemas(dir)? {
            if !expected_keys.contains(stale.as_str()) {
                fs::remove_file(dir.join(&stale))?;
            }
        }
        for (rel, body) in &validated {
            let target = dir.join(rel);
            if let Some(parent) = target.parent() {
                fs::create_dir_all(parent)?;
            }
            fs::write(&target, body)?;
        }
        Ok(validated.into_keys().collect())
    }

    /// Checks that `dir` holds exactly the rendered schemas in `self` with no
    /// missing, out-of-date, or stale `*.schema.json` files.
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
        let found = match existing_schemas(dir) {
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
            match fs::read_to_string(dir.join(rel)) {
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
            out.insert(rel.as_str().to_owned(), render_schema(value));
        }
        Ok(out)
    }
}

fn existing_schemas(dir: &Path) -> io::Result<BTreeSet<String>> {
    if !dir.exists() {
        return Ok(BTreeSet::new());
    }
    let files = DirectorySource::new(dir)
        .list()
        .map_err(|e| io::Error::other(e.to_string()))?;
    Ok(files
        .into_iter()
        .map(|p| p.as_str().to_owned())
        .filter(|p| p.ends_with(".schema.json"))
        .collect())
}
