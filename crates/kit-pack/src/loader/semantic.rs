//! First-class semantic resource provenance and conflict classification.
//!
//! Games contribute non-JSON resources — event scenes, scripts, logical audio
//! cues, formula overrides, UI screens, shaders — whose semantic identity is
//! decoupled from physical filenames (for example two differently named files
//! declaring the same event ID, or `Title.ogg` vs `Title.wav` supplying the
//! same cue). [`Content::classify_semantic_resources`] applies the exact same
//! transitive ordering graph (`requires` / `load_after` / `load_before`),
//! [`Provenance`], and [`Policy`](crate::provenance::Policy) that the loader
//! uses for document fields and physical assets.

use super::Content;
use crate::compose::Provenance;
use crate::manifest::PackId;
use crate::provenance::{ConflictKind, Severity};
use crate::report::{KitPackError, KitPackErrorKind};
use crate::source::{RelPath, SourceError};
use sha2::{Digest as _, Sha256};
use std::collections::BTreeMap;

/// One pack's claim on a logical/semantic resource (such as an event ID,
/// handler target, audio cue, or formula slot).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SemanticClaim {
    /// Logical resource identifier (game-chosen namespace, e.g. `"scene:0x0010"`
    /// or `"audio:bgm/title"`).
    pub resource: String,
    /// Load-order layer index (`0` is the root; overlays are `1..`).
    pub layer: usize,
    /// Pack-relative file path or human-readable source label for diagnostics.
    pub source: String,
    /// SHA-256 digest of the canonical payload; two overlays supplying identical
    /// digests classify as [`ConflictKind::RedundantIdenticalWrite`].
    pub content_hash: [u8; 32],
}

impl SemanticClaim {
    /// Builds a claim by hashing `bytes` with SHA-256.
    #[must_use]
    pub fn from_bytes(
        resource: impl Into<String>,
        layer: usize,
        source: impl Into<String>,
        bytes: &[u8],
    ) -> Self {
        let digest = Sha256::digest(bytes);
        let mut content_hash = [0u8; 32];
        content_hash.copy_from_slice(&digest);
        Self {
            resource: resource.into(),
            layer,
            source: source.into(),
            content_hash,
        }
    }
}

/// Winning supplier for one semantic resource.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SemanticWinner {
    /// Index into the caller's `claims` slice (when constructed via
    /// [`Content::classify_semantic_resources`]).
    pub claim_index: usize,
    /// Winning load-order layer (`0` is the root).
    pub layer: usize,
    /// Winning pack identifier.
    pub pack: PackId,
    /// Source file path or label inside `pack`.
    pub source: String,
}

/// Two overlays claiming the same semantic resource, classified like field
/// writes and asset replacements.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct SemanticConflict {
    /// Semantic resource identifier.
    pub resource: String,
    /// Classification under the load order and content hashes.
    pub kind: ConflictKind,
    /// Earlier overlay supplying the resource.
    pub earlier: PackId,
    /// Source label inside `earlier`.
    pub earlier_source: String,
    /// Later overlay supplying the resource.
    pub later: PackId,
    /// Source label inside `later`.
    pub later_source: String,
}

/// One pack claiming the same semantic resource twice (for example two scene
/// files inside the same mod declaring the same event ID).
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct SemanticDuplicate {
    /// Semantic resource identifier.
    pub resource: String,
    /// Pack that declared the resource more than once.
    pub pack: PackId,
    /// First source label.
    pub earlier_source: String,
    /// Duplicate source label.
    pub later_source: String,
}

/// Result of classifying a set of [`SemanticClaim`]s against a mounted
/// [`Content`]'s load order and conflict policy.
#[derive(Debug, Clone, Default)]
pub struct SemanticResolution {
    /// Winning supplier for each resource. Ordering always follows true layer
    /// order, even when callers supply claims out of order (such as deferred
    /// symbolic compilation).
    pub winners: BTreeMap<String, SemanticWinner>,
    /// All cross-overlay classifications, sorted deterministically.
    pub conflicts: Vec<SemanticConflict>,
    /// Intra-pack duplicates, sorted deterministically.
    pub duplicates: Vec<SemanticDuplicate>,
    /// Invalid layers, intra-pack duplicates, and policy-refused conflicts as
    /// typed pack errors.
    pub errors: Vec<KitPackError>,
}

impl SemanticResolution {
    /// Whether no invalid layers, intra-pack duplicates, or policy-refused
    /// conflicts occurred.
    #[must_use]
    pub fn is_ok(&self) -> bool {
        self.errors.is_empty()
    }
}

impl Content {
    /// Classifies `claims` against this mounted stack's transitive ordering
    /// graph, provenance setting, and conflict policy.
    ///
    /// Claims are grouped by `resource` and sorted stably by `(layer, index)`,
    /// so deferred compilation cannot disturb true load-order precedence.
    /// Claims naming an out-of-range `layer` emit
    /// [`KitPackErrorKind::InvalidSemanticLayer`] regardless of provenance
    /// mode.
    #[must_use]
    pub fn classify_semantic_resources(&self, claims: &[SemanticClaim]) -> SemanticResolution {
        let mut by_resource: BTreeMap<&str, Vec<(usize, &SemanticClaim)>> = BTreeMap::new();
        let mut errors = Vec::new();
        let layer_count = self.layers.len();

        for (idx, claim) in claims.iter().enumerate() {
            if claim.layer >= layer_count {
                errors.push(KitPackError::from(KitPackErrorKind::InvalidSemanticLayer {
                    resource: claim.resource.clone(),
                    layer: claim.layer,
                    layer_count,
                }));
                continue;
            }
            by_resource
                .entry(claim.resource.as_str())
                .or_default()
                .push((idx, claim));
        }

        let mut winners = BTreeMap::new();
        let mut conflicts = Vec::new();
        let mut duplicates = Vec::new();

        for (resource, mut entries) in by_resource {
            entries.sort_by_key(|&(idx, claim)| (claim.layer, idx));

            // Deduplicate per layer while recording any intra-pack duplicates.
            let mut per_layer: Vec<(usize, &SemanticClaim)> = Vec::new();
            for (idx, claim) in entries {
                if let Some(&(_, prev)) = per_layer.last()
                    && prev.layer == claim.layer
                {
                    let dup = SemanticDuplicate {
                        resource: resource.to_owned(),
                        pack: self.layers[claim.layer].id.clone(),
                        earlier_source: prev.source.clone(),
                        later_source: claim.source.clone(),
                    };
                    errors.push(
                        KitPackError::from(KitPackErrorKind::SemanticDuplicate(Box::new(
                            dup.clone(),
                        )))
                        .in_pack(&dup.pack),
                    );
                    duplicates.push(dup);
                    continue;
                }
                per_layer.push((idx, claim));
            }

            if let Some(&(winner_idx, winner_claim)) = per_layer.last() {
                winners.insert(
                    resource.to_owned(),
                    SemanticWinner {
                        claim_index: winner_idx,
                        layer: winner_claim.layer,
                        pack: self.layers[winner_claim.layer].id.clone(),
                        source: winner_claim.source.clone(),
                    },
                );
            }

            if self.options.provenance != Provenance::On {
                continue;
            }

            let overlays: Vec<&SemanticClaim> = per_layer
                .iter()
                .filter_map(|&(_, claim)| (claim.layer > 0).then_some(claim))
                .collect();
            for pair in overlays.windows(2) {
                let (earlier, later) = (pair[0], pair[1]);
                let kind = if earlier.content_hash == later.content_hash {
                    ConflictKind::RedundantIdenticalWrite
                } else if self.is_ordered_after(later.layer, earlier.layer) {
                    ConflictKind::IntentionalOverride
                } else {
                    ConflictKind::UnorderedFieldConflict
                };
                let conflict = SemanticConflict {
                    resource: resource.to_owned(),
                    kind,
                    earlier: self.layers[earlier.layer].id.clone(),
                    earlier_source: earlier.source.clone(),
                    later: self.layers[later.layer].id.clone(),
                    later_source: later.source.clone(),
                };
                if self.options.policy.severity(kind) == Severity::Error {
                    errors.push(
                        KitPackError::from(KitPackErrorKind::SemanticConflict(Box::new(
                            conflict.clone(),
                        )))
                        .in_pack(&conflict.later),
                    );
                }
                conflicts.push(conflict);
            }
        }

        conflicts.sort();
        duplicates.sort();
        SemanticResolution {
            winners,
            conflicts,
            duplicates,
            errors,
        }
    }

    /// Classifies conflicts across multiple candidate asset paths that represent
    /// one logical resource (for example `audio/bgm/title.ogg` and
    /// `audio/bgm/title.wav` supplied by two unordered overlays).
    ///
    /// Within each layer, the first matching candidate in `candidates` is
    /// selected; overlay bytes are read and hashed only when cross-overlay
    /// provenance classification needs to compare two overlays.
    ///
    /// # Errors
    ///
    /// A pack source read failure while hashing an overlay candidate asset.
    pub fn classify_logical_asset(
        &self,
        logical_id: &str,
        candidates: &[&RelPath],
    ) -> Result<SemanticResolution, SourceError> {
        let layers_latest_first = self.resolve_candidate_layers(candidates);
        let overlay_count = layers_latest_first.iter().filter(|a| a.layer > 0).count();
        let need_hashes = self.options.provenance == Provenance::On && overlay_count >= 2;

        let mut claims = Vec::with_capacity(layers_latest_first.len());
        for asset in layers_latest_first.into_iter().rev() {
            let content_hash = if need_hashes && asset.layer > 0 {
                let bytes = asset.read()?;
                let digest = Sha256::digest(&bytes);
                let mut hash = [0u8; 32];
                hash.copy_from_slice(&digest);
                hash
            } else {
                [0u8; 32]
            };
            claims.push(SemanticClaim {
                resource: logical_id.to_owned(),
                layer: asset.layer,
                source: asset.file.as_str().to_owned(),
                content_hash,
            });
        }
        Ok(self.classify_semantic_resources(&claims))
    }
}
