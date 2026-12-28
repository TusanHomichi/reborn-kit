//! Where pack files come from: [`PackSource`] (directory, memory, or a
//! consumer-supplied container). Every JSON file is parsed through
//! [`read_json`] into the shared [`SourceMap`], which counts parses.

use kit_diag::{FileId, JsonNode, SourceMap, SyntaxError};
use std::collections::BTreeMap;
use std::fmt;
use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::Arc;

/// A normalized pack-relative path: `/`-separated, no empty, `.` or `..`
/// segments, no backslashes, NUL, drive prefixes or leading `/`.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct RelPath(String);

/// Why a string is not a [`RelPath`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum RelPathError {
    /// Empty path or empty segment (`a//b`, trailing `/`).
    EmptySegment,
    /// `.` or `..` segment.
    Traversal,
    /// Leading `/`, backslash, `:` or NUL.
    ForbiddenCharacter,
}

impl RelPath {
    /// Validates and wraps `raw`.
    pub fn parse(raw: &str) -> Result<Self, RelPathError> {
        if raw.is_empty() {
            return Err(RelPathError::EmptySegment);
        }
        for segment in raw.split('/') {
            match segment {
                "" => return Err(RelPathError::EmptySegment),
                "." | ".." => return Err(RelPathError::Traversal),
                s if s.contains(['\\', ':', '\0']) => {
                    return Err(RelPathError::ForbiddenCharacter);
                }
                _ => {}
            }
        }
        Ok(Self(raw.to_owned()))
    }

    /// The path text.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }

    /// Path segments.
    pub fn segments(&self) -> impl Iterator<Item = &str> {
        self.0.split('/')
    }

    /// Final segment.
    #[must_use]
    pub fn file_name(&self) -> &str {
        self.0.rsplit('/').next().unwrap_or(&self.0)
    }

    /// Final segment's extension (text after its last `.`), if any.
    #[must_use]
    pub fn extension(&self) -> Option<&str> {
        let name = self.file_name();
        let (stem, ext) = name.rsplit_once('.')?;
        (!stem.is_empty()).then_some(ext)
    }

    /// The path below `dir` (`dir` given without trailing `/`), if inside it.
    #[must_use]
    pub fn strip_dir(&self, dir: &str) -> Option<Self> {
        let rest = self.0.strip_prefix(dir)?.strip_prefix('/')?;
        Some(Self(rest.to_owned()))
    }

    /// `dir/self`.
    #[must_use]
    pub fn under(&self, dir: &str) -> Self {
        Self(format!("{dir}/{}", self.0))
    }

    /// The directory part (without trailing `/`), or `""` at the root.
    #[must_use]
    pub fn parent(&self) -> &str {
        self.0.rsplit_once('/').map_or("", |(dir, _)| dir)
    }
}

impl fmt::Display for RelPath {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// Why a source could not list or read a file.
#[derive(Debug, Clone)]
#[non_exhaustive]
pub enum SourceErrorKind {
    /// Operating-system I/O failure.
    Io(std::io::ErrorKind),
    /// A symlink inside a pack (packs must be plain files).
    Symlink,
    /// A non-regular special file (such as a FIFO, socket, or device node)
    /// inside a pack.
    NotRegularFile,
    /// A file name that is not a valid [`RelPath`].
    InvalidPath(RelPathError),
    /// The file is not in the source.
    NotFound,
    /// A consumer container format failed (typed error inside).
    Container(Arc<dyn std::error::Error + Send + Sync>),
}

/// A typed source failure naming the source and path.
#[derive(Debug, Clone)]
pub struct SourceError {
    /// The source's [`PackSource::label`].
    pub source_label: String,
    /// The pack-relative path involved, when there is one.
    pub path: Option<String>,
    /// What went wrong.
    pub kind: SourceErrorKind,
}

impl fmt::Display for SourceError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.source_label)?;
        if let Some(path) = &self.path {
            write!(f, "/{path}")?;
        }
        match &self.kind {
            SourceErrorKind::Io(kind) => write!(f, ": I/O error ({kind})"),
            SourceErrorKind::Symlink => f.write_str(": symlinks are not allowed in packs"),
            SourceErrorKind::NotRegularFile => {
                f.write_str(": non-regular files are not allowed in packs")
            }
            SourceErrorKind::InvalidPath(e) => write!(f, ": invalid pack path ({e:?})"),
            SourceErrorKind::NotFound => f.write_str(": not found"),
            SourceErrorKind::Container(e) => write!(f, ": container error: {e}"),
        }
    }
}

impl std::error::Error for SourceError {}

/// A read-only tree of pack files.
///
/// The kit never touches the file system except through this trait, so a
/// directory, an in-memory fixture and a consumer-defined archive (a zip, a
/// DOS container) are interchangeable. Hidden entries (a segment starting
/// with `.`) are not part of a pack and are never listed.
pub trait PackSource: Send + Sync {
    /// Stable human label (directory path, archive name).
    fn label(&self) -> &str;
    /// Lossless filesystem path when this source is backed by an on-disk
    /// directory or file.
    fn path(&self) -> Option<&Path> {
        None
    }
    /// Every file in the pack, sorted.
    fn list(&self) -> Result<Vec<RelPath>, SourceError>;
    /// The bytes of one file.
    fn read(&self, path: &RelPath) -> Result<Vec<u8>, SourceError>;
}

/// Opens consumer-defined pack containers found in a `mods/` directory.
///
/// The seam for archive formats: discovery asks each registered format
/// whether it claims a plain file, and the format returns a [`PackSource`].
pub trait ContainerFormat: Sync {
    /// Whether this format handles the file named `file_name`.
    fn claims(&self, file_name: &str) -> bool;
    /// Opens the container at `path`.
    fn open(&self, path: &Path) -> Result<Box<dyn PackSource>, SourceError>;
}

/// A pack stored as a plain directory.
#[derive(Debug, Clone)]
pub struct DirectorySource {
    root: PathBuf,
    label: String,
}

impl DirectorySource {
    /// A source rooted at `root`.
    #[must_use]
    pub fn new(root: impl Into<PathBuf>) -> Self {
        let root = root.into();
        let label = root.display().to_string();
        Self { root, label }
    }

    fn error(&self, path: Option<String>, kind: SourceErrorKind) -> SourceError {
        SourceError {
            source_label: self.label.clone(),
            path,
            kind,
        }
    }

    fn walk(&self, dir: &Path, prefix: &str, out: &mut Vec<RelPath>) -> Result<(), SourceError> {
        let entries = fs::read_dir(dir)
            .map_err(|e| self.error(Some(prefix.to_owned()), SourceErrorKind::Io(e.kind())))?;
        for entry in entries {
            let entry = entry
                .map_err(|e| self.error(Some(prefix.to_owned()), SourceErrorKind::Io(e.kind())))?;
            let name = entry.file_name().to_string_lossy().into_owned();
            if name.starts_with('.') {
                continue;
            }
            let rel = if prefix.is_empty() {
                name.clone()
            } else {
                format!("{prefix}/{name}")
            };
            let kind = entry
                .file_type()
                .map_err(|e| self.error(Some(rel.clone()), SourceErrorKind::Io(e.kind())))?;
            if kind.is_symlink() {
                return Err(self.error(Some(rel), SourceErrorKind::Symlink));
            }
            if kind.is_dir() {
                self.walk(&entry.path(), &rel, out)?;
            } else if kind.is_file() {
                let path = RelPath::parse(&rel)
                    .map_err(|e| self.error(Some(rel.clone()), SourceErrorKind::InvalidPath(e)))?;
                out.push(path);
            } else {
                return Err(self.error(Some(rel), SourceErrorKind::NotRegularFile));
            }
        }
        Ok(())
    }
}

impl PackSource for DirectorySource {
    fn label(&self) -> &str {
        &self.label
    }

    fn path(&self) -> Option<&Path> {
        Some(&self.root)
    }

    fn list(&self) -> Result<Vec<RelPath>, SourceError> {
        let mut out = Vec::new();
        self.walk(&self.root, "", &mut out)?;
        out.sort();
        Ok(out)
    }

    fn read(&self, path: &RelPath) -> Result<Vec<u8>, SourceError> {
        // Check every relative segment inside `self.root` without following
        // symlinks so neither an intermediate directory nor the target leaf
        // can escape the pack root via a symlink, and special files (FIFOs,
        // sockets, device nodes) are rejected without blocking.
        let mut full = self.root.clone();
        let segments: Vec<&str> = path.segments().collect();
        for (idx, seg) in segments.iter().enumerate() {
            full.push(seg);
            let meta = fs::symlink_metadata(&full).map_err(|e| {
                let kind = if e.kind() == std::io::ErrorKind::NotFound {
                    SourceErrorKind::NotFound
                } else {
                    SourceErrorKind::Io(e.kind())
                };
                self.error(Some(path.to_string()), kind)
            })?;
            let ft = meta.file_type();
            if ft.is_symlink() {
                return Err(self.error(Some(path.to_string()), SourceErrorKind::Symlink));
            }
            let is_leaf = idx + 1 == segments.len();
            if is_leaf {
                if !ft.is_file() {
                    return Err(self.error(Some(path.to_string()), SourceErrorKind::NotRegularFile));
                }
            } else if !ft.is_dir() {
                return Err(self.error(Some(path.to_string()), SourceErrorKind::NotRegularFile));
            }
        }
        let mut file = kit_io::open_regular_nofollow(&full).map_err(|e| {
            let kind = match e.kind() {
                std::io::ErrorKind::NotFound => SourceErrorKind::NotFound,
                std::io::ErrorKind::InvalidInput => SourceErrorKind::NotRegularFile,
                other => {
                    if fs::symlink_metadata(&full).is_ok_and(|m| m.file_type().is_symlink()) {
                        SourceErrorKind::Symlink
                    } else {
                        SourceErrorKind::Io(other)
                    }
                }
            };
            self.error(Some(path.to_string()), kind)
        })?;
        let mut bytes = Vec::new();
        file.read_to_end(&mut bytes)
            .map_err(|e| self.error(Some(path.to_string()), SourceErrorKind::Io(e.kind())))?;
        Ok(bytes)
    }
}

/// A pack held in memory (tests, generated packs, decoded archives).
#[derive(Debug, Clone, Default)]
pub struct MemorySource {
    label: String,
    files: BTreeMap<RelPath, Vec<u8>>,
}

impl MemorySource {
    /// An empty source labelled `label`.
    #[must_use]
    pub fn new(label: impl Into<String>) -> Self {
        Self {
            label: label.into(),
            files: BTreeMap::new(),
        }
    }

    /// Adds a file; panics on an invalid path (fixtures are code).
    #[must_use]
    pub fn with(mut self, path: &str, bytes: impl Into<Vec<u8>>) -> Self {
        self.insert(path, bytes);
        self
    }

    /// Adds a file; panics on an invalid path (fixtures are code).
    pub fn insert(&mut self, path: &str, bytes: impl Into<Vec<u8>>) {
        let rel =
            RelPath::parse(path).unwrap_or_else(|e| panic!("invalid fixture path {path:?}: {e:?}"));
        self.files.insert(rel, bytes.into());
    }
}

impl PackSource for MemorySource {
    fn label(&self) -> &str {
        &self.label
    }

    fn list(&self) -> Result<Vec<RelPath>, SourceError> {
        Ok(self
            .files
            .keys()
            .filter(|p| !p.segments().any(|s| s.starts_with('.')))
            .cloned()
            .collect())
    }

    fn read(&self, path: &RelPath) -> Result<Vec<u8>, SourceError> {
        self.files.get(path).cloned().ok_or_else(|| SourceError {
            source_label: self.label.clone(),
            path: Some(path.to_string()),
            kind: SourceErrorKind::NotFound,
        })
    }
}

/// Reads `path` from `source` and parses it into `sources`, so every pack
/// file is registered (and counted) in one place.
///
/// # Errors
///
/// The source failed to read, or the bytes are not JSON (the file is still
/// registered so the error renders against its text).
pub fn read_json(
    sources: &mut SourceMap,
    source: &dyn PackSource,
    path: &RelPath,
) -> Result<(FileId, JsonNode), FileError> {
    read_json_hashed(sources, source, path).map(|(file, node, _)| (file, node))
}

/// As [`read_json`], additionally returning the SHA-256 digest of the exact raw
/// source bytes prior to UTF-8 BOM stripping or `SourceMap` text storage.
pub(crate) fn read_json_hashed(
    sources: &mut SourceMap,
    source: &dyn PackSource,
    path: &RelPath,
) -> Result<(FileId, JsonNode, [u8; 32]), FileError> {
    let bytes = source.read(path).map_err(FileError::Source)?;
    let digest = crate::loader::fingerprint::sha256_bytes(&bytes);
    let (file, node) = sources
        .parse(source.label(), path.as_str(), bytes)
        .map_err(|(file, e)| FileError::Syntax(file, e))?;
    Ok((file, node, digest))
}

/// A file that could not be read or parsed.
#[derive(Debug, Clone)]
#[non_exhaustive]
pub enum FileError {
    /// Reading failed.
    Source(SourceError),
    /// The text is not valid JSON.
    Syntax(FileId, SyntaxError),
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rel_paths_reject_traversal_and_platform_tricks() {
        assert!(RelPath::parse("data/items.json").is_ok());
        assert_eq!(RelPath::parse("../x"), Err(RelPathError::Traversal));
        assert_eq!(RelPath::parse("a//b"), Err(RelPathError::EmptySegment));
        assert_eq!(RelPath::parse("/abs"), Err(RelPathError::EmptySegment));
        assert_eq!(
            RelPath::parse("c:/x"),
            Err(RelPathError::ForbiddenCharacter)
        );
        assert_eq!(
            RelPath::parse("a\\b"),
            Err(RelPathError::ForbiddenCharacter)
        );
        let p = RelPath::parse("assets/sprites/hero.png").expect("valid");
        assert_eq!(p.extension(), Some("png"));
        assert_eq!(
            p.strip_dir("assets").expect("inside").as_str(),
            "sprites/hero.png"
        );
        assert!(p.strip_dir("asset").is_none());
        assert_eq!(RelPath::parse(".hidden").expect("valid").extension(), None);
    }

    #[test]
    fn dir_source_rejects_symlinks_and_skips_hidden_entries() {
        let dir = tempfile::tempdir().expect("tempdir");
        fs::create_dir_all(dir.path().join("a")).expect("mkdir");
        fs::write(dir.path().join("a/x.json"), "{}").expect("write");
        fs::write(dir.path().join(".DS_Store"), "junk").expect("write");
        let src = DirectorySource::new(dir.path());
        let listed: Vec<String> = src
            .list()
            .expect("list")
            .iter()
            .map(ToString::to_string)
            .collect();
        assert_eq!(listed, ["a/x.json"]);
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(dir.path().join("a/x.json"), dir.path().join("link.json"))
                .expect("symlink");
            let err = src.list().expect_err("symlink");
            assert!(matches!(err.kind, SourceErrorKind::Symlink));
            // Also reject reading through a symlinked parent directory.
            std::os::unix::fs::symlink(dir.path().join("a"), dir.path().join("dir_link"))
                .expect("dir symlink");
            let rel = RelPath::parse("dir_link/x.json").expect("valid");
            let err = src.read(&rel).expect_err("symlinked parent");
            assert!(matches!(err.kind, SourceErrorKind::Symlink));
        }
    }

    #[cfg(unix)]
    #[test]
    fn dir_source_rejects_fifos_in_list_and_read_without_blocking() {
        let dir = tempfile::tempdir().expect("tempdir");
        fs::create_dir_all(dir.path().join("assets")).expect("mkdir");
        let fifo = dir.path().join("assets/pipe.bin");
        let status = std::process::Command::new("mkfifo")
            .arg(&fifo)
            .status()
            .expect("spawn mkfifo");
        assert!(status.success(), "mkfifo must succeed");

        let src = DirectorySource::new(dir.path());
        let list_err = src.list().expect_err("list must reject FIFO");
        assert!(matches!(list_err.kind, SourceErrorKind::NotRegularFile));
        assert_eq!(list_err.path.as_deref(), Some("assets/pipe.bin"));

        let rel = RelPath::parse("assets/pipe.bin").expect("valid");
        let read_err = src.read(&rel).expect_err("read must reject FIFO");
        assert!(matches!(read_err.kind, SourceErrorKind::NotRegularFile));
    }

    #[test]
    fn read_json_counts_every_parse_and_registers_failures() {
        let src = MemorySource::new("mem")
            .with("a.json", "{}")
            .with("b.json", "[");
        let mut map = SourceMap::new();
        let a = RelPath::parse("a.json").expect("valid");
        let b = RelPath::parse("b.json").expect("valid");
        read_json(&mut map, &src, &a).expect("ok");
        assert!(matches!(
            read_json(&mut map, &src, &b),
            Err(FileError::Syntax(_, _))
        ));
        assert_eq!(map.len(), 2, "the failed file is registered too");
        assert!(map.parse_counts().values().all(|&n| n == 1));
        let missing = RelPath::parse("c.json").expect("valid");
        assert!(matches!(
            read_json(&mut map, &src, &missing),
            Err(FileError::Source(SourceError {
                kind: SourceErrorKind::NotFound,
                ..
            }))
        ));
    }
}
