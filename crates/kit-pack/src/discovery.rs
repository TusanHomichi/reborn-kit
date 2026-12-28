//! Opening packs and scanning `mods/` and any other places a game keeps
//! packs.
//!
//! Every candidate ends up in the result: a valid [`OpenPack`], an
//! `Invalid` entry carrying its typed error (bad `mod.json`, legacy
//! `pack.json`, an unreadable place), or an `Ignored` entry with the
//! reason. Nothing is dropped silently, and duplicate ids are left for the
//! resolver to report. A saved [`ModEntry`](crate::resolver::ModEntry) is
//! an id, never a path: moving a pack between scanned places keeps its
//! entry, and the places themselves are the game's to keep (for example in
//! its settings block).

use crate::manifest::{GameExt, LEGACY_MANIFEST_FILES, MANIFEST_FILE, PackId, PackManifest};
use crate::report::{KitPackError, KitPackErrorKind};
use crate::source::{
    ContainerFormat, DirectorySource, PackSource, SourceError, SourceErrorKind, read_json_hashed,
};
use kit_diag::{FileId, JsonNode, SourceMap};
use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;

/// Internal metadata retained alongside an opened pack (boxed so
/// `OpenPack` and `DiscoveryEntry` stay compact).
#[derive(Debug)]
pub(crate) struct OpenPackMeta {
    pub(crate) manifest_sha256: [u8; 32],
    pub(crate) discovery_path: Option<PathBuf>,
}

/// A pack whose `mod.json` decoded and validated.
pub struct OpenPack<Ext> {
    /// The descriptor.
    pub manifest: PackManifest<Ext>,
    /// Where its files come from (shared with any content mounted from it,
    /// which reads lazy documents and reloads through it).
    pub source: Arc<dyn PackSource>,
    /// The parsed `mod.json` in the source map.
    pub manifest_file: FileId,
    /// Manifest raw digest and lossless discovery path.
    pub(crate) meta: Box<OpenPackMeta>,
}

impl<Ext> OpenPack<Ext> {
    /// Lossless filesystem path of this pack (from discovery or its directory
    /// source), if it came from disk.
    #[must_use]
    pub fn path(&self) -> Option<&Path> {
        self.meta
            .discovery_path
            .as_deref()
            .or_else(|| self.source.path())
    }
}

impl<Ext: std::fmt::Debug> std::fmt::Debug for OpenPack<Ext> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("OpenPack")
            .field("manifest", &self.manifest)
            .field("source", &self.source.label())
            .finish_non_exhaustive()
    }
}

/// Why a `mods/` entry is not a pack (and is therefore not loaded).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum IgnoredReason {
    /// A folder with neither `mod.json` nor a legacy descriptor.
    NoDescriptor,
    /// A plain file no registered container format claims.
    UnclaimedFile,
}

/// One entry found under `mods/`.
#[derive(Debug)]
pub enum DiscoveryEntry<Ext> {
    /// A valid pack.
    Pack(OpenPack<Ext>),
    /// A pack candidate that failed; shown to the player, never loaded.
    Invalid {
        /// Source label (folder or archive path).
        label: String,
        /// The id its `mod.json` claims, when that member alone is a valid
        /// id: the resolver keeps the player's entry for it, so fixing the
        /// pack restores its place.
        id: Option<PackId>,
        /// The typed failure.
        error: KitPackError,
    },
    /// Not a pack candidate at all; reported so the player can see why.
    Ignored {
        /// Entry path.
        label: String,
        /// Why it is not a candidate.
        reason: IgnoredReason,
    },
}

/// Whether discovery failed before it could identify the candidate.
/// Until the next complete scan, saved ids unmatched by discovery might
/// belong to this source. A listed file that vanished during the read
/// counts as an incomplete scan. A malformed manifest or a disallowed
/// link inside a pack is a conclusive validation failure.
#[must_use]
pub fn is_unreadable(id: Option<&PackId>, error: &KitPackError) -> bool {
    id.is_none()
        && matches!(
            error.kind.as_ref(),
            KitPackErrorKind::Source(source)
                if matches!(source.kind, SourceErrorKind::Io(_) | SourceErrorKind::NotFound)
        )
}

/// Opens one pack: lists its files once, requires `mod.json`, rejects legacy
/// descriptor names, and decodes the manifest.
///
/// # Errors
///
/// A listing failure, a missing or legacy descriptor, or an invalid
/// manifest.
pub fn open_pack<Ext: GameExt>(
    source: Arc<dyn PackSource>,
    sources: &mut SourceMap,
) -> Result<OpenPack<Ext>, KitPackError> {
    open_claiming(source, None, sources).map_err(|(error, _)| error)
}

/// [`open_pack`], with the id a failed `mod.json` claims.
fn open_claiming<Ext: GameExt>(
    source: Arc<dyn PackSource>,
    discovery_path: Option<PathBuf>,
    sources: &mut SourceMap,
) -> Result<OpenPack<Ext>, (KitPackError, Option<PackId>)> {
    let files = source
        .list()
        .map_err(|e| (KitPackErrorKind::Source(e).into(), None))?;
    if let Some(legacy) = LEGACY_MANIFEST_FILES
        .iter()
        .find(|name| files.iter().any(|f| f.as_str() == **name))
    {
        return Err((
            KitPackErrorKind::LegacyManifest { found: legacy }.into(),
            None,
        ));
    }
    let Some(manifest_path) = files.iter().find(|f| f.as_str() == MANIFEST_FILE) else {
        return Err((KitPackErrorKind::MissingManifest.into(), None));
    };
    let (file, node, manifest_sha256) = read_json_hashed(sources, source.as_ref(), manifest_path)
        .map_err(|e| (KitPackError::file(e), None))?;
    let manifest =
        PackManifest::<Ext>::from_node(file, &node).map_err(|e| (e, claimed_id(&node)))?;
    Ok(OpenPack {
        manifest,
        source,
        manifest_file: file,
        meta: Box::new(OpenPackMeta {
            manifest_sha256,
            discovery_path,
        }),
    })
}

/// The `id` member of a manifest that failed, when it is a valid id.
fn claimed_id(manifest: &JsonNode) -> Option<PackId> {
    PackId::new(manifest.member("id")?.value.as_str()?).ok()
}

fn listing_error(dir: &Path, e: &std::io::Error) -> KitPackError {
    KitPackErrorKind::Source(SourceError {
        source_label: dir.display().to_string(),
        path: None,
        kind: SourceErrorKind::Io(e.kind()),
    })
    .into()
}

/// One place [`discover`] looks for packs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ScanPath {
    /// A folder of packs, scanned like `mods/` ([`discover_mods`]).
    Folder(PathBuf),
    /// One pack: its folder, or a container file a registered format
    /// claims.
    Pack(PathBuf),
}

impl ScanPath {
    /// Include a pack when installed or inaccessible. Only a genuinely
    /// absent path (for example a base not yet imported) is skipped.
    /// Broken links anywhere in the path must reach [`discover`] so a
    /// settings upgrade can tell that the scan is incomplete.
    #[must_use]
    pub fn optional_pack(path: &Path) -> Option<Self> {
        (!absent(path)).then(|| Self::Pack(path.to_path_buf()))
    }
}

// NotFound can mean a missing directory or a broken link. Inspect the
// nearest existing component without following its final link. A working
// link to a directory may still have a legitimately absent child.
fn absent(path: &Path) -> bool {
    // Drop trailing separators so symlink_metadata can see the link itself.
    let path: PathBuf = path.components().collect();
    for prefix in path.ancestors() {
        match fs::symlink_metadata(prefix) {
            Ok(meta) => {
                return prefix != path
                    && (meta.is_dir()
                        || (meta.is_symlink() && fs::metadata(prefix).is_ok_and(|m| m.is_dir())));
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(_) => return false,
        }
    }
    true
}

/// Scans `mods_dir`: each visible folder is a pack candidate, each visible
/// file is offered to `containers`. Entries starting with `.` or `_` are
/// private by convention and skipped. A missing `mods_dir` is empty.
///
/// # Errors
///
/// Listing fails if the folder is inaccessible, including through a broken
/// link. An individual entry's failure yields a [`DiscoveryEntry::Invalid`] row.
pub fn discover_mods<Ext: GameExt>(
    mods_dir: &Path,
    containers: &[&dyn ContainerFormat],
    sources: &mut SourceMap,
) -> Result<Vec<DiscoveryEntry<Ext>>, KitPackError> {
    Ok(listing(mods_dir)?
        .iter()
        .map(|path| candidate(path, containers, sources, false))
        .collect())
}

/// Scans every place in `paths`, in order, into one list: a folder as
/// [`discover_mods`] scans `mods/` (a missing one is empty), a pack path as
/// that one pack. A place that cannot be read is an
/// [`DiscoveryEntry::Invalid`] row like a broken pack, so one bad place
/// never hides the others. A pack reached from two places (a pack path
/// inside a scanned folder) is one candidate, at its first place. Naming a
/// directory explicitly requires its descriptor even if a folder scan
/// would ignore the directory.
pub fn discover<Ext: GameExt>(
    paths: &[ScanPath],
    containers: &[&dyn ContainerFormat],
    sources: &mut SourceMap,
) -> Vec<DiscoveryEntry<Ext>> {
    let mut out = Vec::new();
    let mut seen = BTreeMap::new();
    for place in paths {
        let (found, named) = match place {
            ScanPath::Folder(dir) => (listing(dir), false),
            ScanPath::Pack(path) => (
                fs::metadata(path)
                    .map(|_| vec![path.clone()])
                    .map_err(|e| listing_error(path, &e)),
                true,
            ),
        };
        let found = match found {
            Ok(found) => found,
            Err(error) => {
                let (ScanPath::Folder(at) | ScanPath::Pack(at)) = place;
                out.push(DiscoveryEntry::Invalid {
                    label: at.display().to_string(),
                    id: None,
                    error,
                });
                continue;
            }
        };
        for path in found {
            // Listed a moment ago, so it resolves; the literal path is
            // the identity of one that vanished since.
            let same = fs::canonicalize(&path).unwrap_or_else(|_| path.clone());
            if let Some(&index) = seen.get(&same) {
                // A folder listing ignores ordinary directories. An explicit
                // request for one still needs the missing-manifest diagnostic.
                if named
                    && matches!(
                        out[index],
                        DiscoveryEntry::Ignored {
                            reason: IgnoredReason::NoDescriptor,
                            ..
                        }
                    )
                {
                    out[index] = candidate(&path, containers, sources, true);
                }
            } else {
                seen.insert(same, out.len());
                out.push(candidate(&path, containers, sources, named));
            }
        }
    }
    out
}

/// The visible entries of `dir`, sorted (entries starting with `.` or
/// `_` are private by convention); a missing `dir` has none.
fn listing(dir: &Path) -> Result<Vec<PathBuf>, KitPackError> {
    let read = match fs::read_dir(dir) {
        Ok(read) => read,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound && absent(dir) => return Ok(Vec::new()),
        Err(e) => return Err(listing_error(dir, &e)),
    };
    let mut paths = read
        .map(|entry| entry.map(|e| e.path()))
        .collect::<Result<Vec<_>, _>>()
        .map_err(|e| listing_error(dir, &e))?;
    paths.retain(|path| {
        let name = file_name(path);
        !name.starts_with('.') && !name.starts_with('_')
    });
    paths.sort();
    Ok(paths)
}

fn file_name(path: &Path) -> String {
    path.file_name()
        .map_or_else(String::new, |n| n.to_string_lossy().into_owned())
}

// Only absence proves this is an ordinary folder. Permission and other
// I/O errors must reach the caller before it can persist a partial scan.
// Non-directory special files (such as a FIFO named `mod.json`) also route
// into pack validation so they surface as `Invalid(NotRegularFile)`.
fn has_descriptor(path: &Path) -> std::io::Result<bool> {
    for name in std::iter::once(MANIFEST_FILE).chain(LEGACY_MANIFEST_FILES.iter().copied()) {
        match fs::symlink_metadata(path.join(name)) {
            Ok(meta) if !meta.is_dir() => return Ok(true),
            Ok(_) => {}
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => return Err(e),
        }
    }
    // NotFound for every name could also mean the folder disappeared
    // after its parent was listed.
    fs::metadata(path)?;
    Ok(false)
}

/// One folder or file as a pack candidate. A folder without a descriptor
/// found while scanning is not a candidate; named on its own (`named`), it
/// is a pack that lacks its `mod.json`.
fn candidate<Ext: GameExt>(
    path: &Path,
    containers: &[&dyn ContainerFormat],
    sources: &mut SourceMap,
    named: bool,
) -> DiscoveryEntry<Ext> {
    let label = path.display().to_string();
    let invalid = |e| DiscoveryEntry::Invalid {
        label: label.clone(),
        id: None,
        error: listing_error(path, &e),
    };
    let metadata = match fs::metadata(path) {
        Ok(meta) => meta,
        Err(e) => return invalid(e),
    };
    if metadata.is_dir() {
        if !named {
            match has_descriptor(path) {
                Err(e) => return invalid(e),
                Ok(false) => {
                    return DiscoveryEntry::Ignored {
                        label,
                        reason: IgnoredReason::NoDescriptor,
                    };
                }
                Ok(true) => {}
            }
        }
        let entry = entry_for(
            Arc::new(DirectorySource::new(path)),
            Some(path.to_path_buf()),
            label.clone(),
            sources,
        );
        // A scanned folder passed has_descriptor. Losing the descriptor
        // before the source lists its files is also an incomplete scan.
        if !named
            && matches!(&entry, DiscoveryEntry::Invalid { error, .. }
            if matches!(*error.kind, KitPackErrorKind::MissingManifest))
        {
            return invalid(std::io::ErrorKind::NotFound.into());
        }
        return entry;
    }
    if !metadata.is_file() {
        return DiscoveryEntry::Invalid {
            label: label.clone(),
            id: None,
            error: KitPackErrorKind::Source(SourceError {
                source_label: label,
                path: None,
                kind: SourceErrorKind::NotRegularFile,
            })
            .into(),
        };
    }
    match containers.iter().find(|c| c.claims(&file_name(path))) {
        Some(format) => {
            let file = match kit_io::open_regular_nonblocking(path) {
                Ok(file) => file,
                Err(err) => {
                    let kind = match err {
                        kit_io::RegularOpenError::NotFound => SourceErrorKind::NotFound,
                        kit_io::RegularOpenError::Symlink => SourceErrorKind::Symlink,
                        kit_io::RegularOpenError::NotRegularFile => SourceErrorKind::NotRegularFile,
                        kit_io::RegularOpenError::Io(e) => SourceErrorKind::Io(e.kind()),
                    };
                    return DiscoveryEntry::Invalid {
                        label: label.clone(),
                        id: None,
                        error: KitPackErrorKind::Source(SourceError {
                            source_label: label,
                            path: None,
                            kind,
                        })
                        .into(),
                    };
                }
            };
            match format.open_file(path, file) {
                Ok(source) => {
                    entry_for(Arc::from(source), Some(path.to_path_buf()), label, sources)
                }
                Err(e) => DiscoveryEntry::Invalid {
                    label,
                    id: None,
                    error: KitPackErrorKind::Source(e).into(),
                },
            }
        }
        None => DiscoveryEntry::Ignored {
            label,
            reason: IgnoredReason::UnclaimedFile,
        },
    }
}

fn entry_for<Ext: GameExt>(
    source: Arc<dyn PackSource>,
    discovery_path: Option<PathBuf>,
    label: String,
    sources: &mut SourceMap,
) -> DiscoveryEntry<Ext> {
    match open_claiming(source, discovery_path, sources) {
        Ok(pack) => DiscoveryEntry::Pack(pack),
        Err((error, id)) => DiscoveryEntry::Invalid { label, id, error },
    }
}
