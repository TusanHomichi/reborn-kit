//! Assets: which pack supplies each file and where that file sits inside
//! it, and what two overlays supplying one file make of each other.

use super::Content;
use crate::compose::Provenance;
use crate::content::ASSETS_DIR;
use crate::manifest::PackId;
use crate::provenance::{ConflictKind, Severity};
use crate::report::{KitPackError, KitPackErrorKind};
use crate::source::{PackSource, RelPath, SourceError};
use std::fmt;

/// Two overlays supplying the same asset, classified like two writes of
/// one document field.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct AssetConflict {
    /// Asset path (below `assets/` in an overlay).
    pub path: RelPath,
    /// Classification: the same bytes are a redundant write; otherwise the
    /// later pack overrides on purpose only when it is ordered after the
    /// earlier one (`requires`, `load_after` or `load_before`).
    pub kind: ConflictKind,
    /// The pack whose file the later one replaces.
    pub earlier: PackId,
    /// The pack whose file wins.
    pub later: PackId,
}

/// The file that supplies an asset: the pack it comes from and its path
/// inside that pack (`<path>` in a root, `assets/<path>` in an overlay).
pub struct AssetFile<'c> {
    /// Load-order layer (0 is the root).
    pub layer: usize,
    /// The pack supplying it.
    pub pack: &'c PackId,
    /// Its path inside that pack.
    pub file: RelPath,
    source: &'c dyn PackSource,
}

impl fmt::Debug for AssetFile<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("AssetFile")
            .field("layer", &self.layer)
            .field("pack", &self.pack)
            .field("file", &self.file)
            .finish_non_exhaustive()
    }
}

impl AssetFile<'_> {
    /// The asset's bytes, read from the pack that supplies it.
    ///
    /// # Errors
    ///
    /// The pack source's read failure.
    pub fn read(&self) -> Result<Vec<u8>, SourceError> {
        self.source.read(&self.file)
    }
}

impl Content {
    /// The file supplying asset `path` (the latest layer wins), or `None`
    /// when no active pack has it. The one place a root's `<path>` and an
    /// overlay's `assets/<path>` are told apart.
    #[must_use]
    pub fn asset(&self, path: &RelPath) -> Option<AssetFile<'_>> {
        let found = self.assets.get(path)?;
        let layer = &self.layers[found.layer];
        Some(AssetFile {
            layer: found.layer,
            pack: &layer.id,
            file: self.asset_file(found.layer, path),
            source: layer.source.as_ref(),
        })
    }

    /// Asset conflicts between overlays, sorted. Recorded when provenance
    /// is on, like document conflicts; the ones the policy refuses are
    /// load errors too.
    #[must_use]
    pub fn asset_conflicts(&self) -> &[AssetConflict] {
        &self.asset_conflicts
    }

    fn asset_file(&self, layer: usize, path: &RelPath) -> RelPath {
        if layer == 0 {
            path.clone()
        } else {
            path.under(ASSETS_DIR)
        }
    }

    /// Classifies every overlay that replaces another overlay's asset
    /// against the one it replaces, and returns the conflicts the policy
    /// refuses as errors. A root's asset is base data: replacing it is what
    /// overlays are for.
    pub(super) fn classify_assets(&mut self) -> Vec<KitPackError> {
        if self.options.provenance != Provenance::On {
            return Vec::new();
        }
        let mut found = Vec::new();
        let mut errors = Vec::new();
        for (path, layers) in &self.asset_layers {
            let overlays: Vec<usize> = layers.iter().copied().filter(|&l| l > 0).collect();
            for pair in overlays.windows(2) {
                let (earlier, later) = (pair[0], pair[1]);
                let kind = if self.same_bytes(path, earlier, later) {
                    ConflictKind::RedundantIdenticalWrite
                } else if self.reach[later - 1][earlier - 1] {
                    ConflictKind::IntentionalOverride
                } else {
                    ConflictKind::UnorderedFieldConflict
                };
                let conflict = AssetConflict {
                    path: path.clone(),
                    kind,
                    earlier: self.layers[earlier].id.clone(),
                    later: self.layers[later].id.clone(),
                };
                if self.options.policy.severity(kind) == Severity::Error {
                    errors.push(
                        KitPackError::from(KitPackErrorKind::AssetConflict(conflict.clone()))
                            .in_pack(&conflict.later),
                    );
                }
                found.push(conflict);
            }
        }
        found.sort();
        self.asset_conflicts = found;
        errors
    }

    /// Whether two layers' files for `path` hold the same bytes (an
    /// unreadable file is never the same).
    fn same_bytes(&self, path: &RelPath, a: usize, b: usize) -> bool {
        let read = |l: usize| self.layers[l].source.read(&self.asset_file(l, path)).ok();
        matches!((read(a), read(b)), (Some(x), Some(y)) if x == y)
    }
}
