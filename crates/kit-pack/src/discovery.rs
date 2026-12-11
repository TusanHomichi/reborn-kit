//! Opening packs and scanning `mods/`.
//!
//! Every candidate under `mods/` ends up in the result: a valid [`OpenPack`], an
//! `Invalid` entry carrying its typed error (bad `mod.json`, legacy
//! `pack.json`), or an `Ignored` entry with the reason. Nothing is dropped
//! silently, and duplicate ids are left for the resolver to report.

use crate::manifest::{GameExt, LEGACY_MANIFEST_FILES, MANIFEST_FILE, PackId, PackManifest};
use crate::report::{KitPackError, KitPackErrorKind};
use crate::source::{
    ContainerFormat, DirectorySource, PackSource, SourceError, SourceErrorKind, read_json,
};
use kit_diag::{FileId, JsonNode, SourceMap};
use std::fs;
use std::path::Path;
use std::sync::Arc;

/// A pack whose `mod.json` decoded and validated.
pub struct OpenPack<Ext> {
    /// The descriptor.
    pub manifest: PackManifest<Ext>,
    /// Where its files come from (shared with any content mounted from it,
    /// which reads lazy documents and reloads through it).
    pub source: Arc<dyn PackSource>,
    /// The parsed `mod.json` in the source map.
    pub manifest_file: FileId,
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
    open_claiming(source, sources).map_err(|(error, _)| error)
}

/// [`open_pack`], with the id a failed `mod.json` claims.
fn open_claiming<Ext: GameExt>(
    source: Arc<dyn PackSource>,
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
    let (file, node) = read_json(sources, source.as_ref(), manifest_path)
        .map_err(|e| (KitPackError::file(e), None))?;
    let manifest =
        PackManifest::<Ext>::from_node(file, &node).map_err(|e| (e, claimed_id(&node)))?;
    Ok(OpenPack {
        manifest,
        source,
        manifest_file: file,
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

/// Scans `mods_dir`: each visible folder is a pack candidate, each visible
/// file is offered to `containers`. Entries starting with `.` or `_` are
/// private by convention and skipped. A missing `mods_dir` is empty.
///
/// # Errors
///
/// Only when `mods_dir` exists but cannot be listed; every entry's own
/// failure is an [`DiscoveryEntry::Invalid`] row instead.
pub fn discover_mods<Ext: GameExt>(
    mods_dir: &Path,
    containers: &[&dyn ContainerFormat],
    sources: &mut SourceMap,
) -> Result<Vec<DiscoveryEntry<Ext>>, KitPackError> {
    let read = match fs::read_dir(mods_dir) {
        Ok(read) => read,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => return Err(listing_error(mods_dir, &e)),
    };
    let mut paths = read
        .map(|entry| entry.map(|e| e.path()))
        .collect::<Result<Vec<_>, _>>()
        .map_err(|e| listing_error(mods_dir, &e))?;
    paths.sort();
    let mut out = Vec::new();
    for path in paths {
        let name = path
            .file_name()
            .map_or_else(String::new, |n| n.to_string_lossy().into_owned());
        if name.starts_with('.') || name.starts_with('_') {
            continue;
        }
        let label = path.display().to_string();
        if path.is_dir() {
            let has_descriptor = std::iter::once(MANIFEST_FILE)
                .chain(LEGACY_MANIFEST_FILES.iter().copied())
                .any(|f| path.join(f).is_file());
            if !has_descriptor {
                out.push(DiscoveryEntry::Ignored {
                    label,
                    reason: IgnoredReason::NoDescriptor,
                });
                continue;
            }
            out.push(entry_for(
                Arc::new(DirectorySource::new(&path)),
                label,
                sources,
            ));
        } else if let Some(format) = containers.iter().find(|c| c.claims(&name)) {
            match format.open(&path) {
                Ok(source) => out.push(entry_for(Arc::from(source), label, sources)),
                Err(e) => out.push(DiscoveryEntry::Invalid {
                    label,
                    id: None,
                    error: KitPackErrorKind::Source(e).into(),
                }),
            }
        } else {
            out.push(DiscoveryEntry::Ignored {
                label,
                reason: IgnoredReason::UnclaimedFile,
            });
        }
    }
    Ok(out)
}

fn entry_for<Ext: GameExt>(
    source: Arc<dyn PackSource>,
    label: String,
    sources: &mut SourceMap,
) -> DiscoveryEntry<Ext> {
    match open_claiming(source, sources) {
        Ok(pack) => DiscoveryEntry::Pack(pack),
        Err((error, id)) => DiscoveryEntry::Invalid { label, id, error },
    }
}
