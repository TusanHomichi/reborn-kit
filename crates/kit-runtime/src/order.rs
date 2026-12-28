//! Pack load-order graph used to classify exclusive hook and provider overrides.

use kit_pack::Content;
use kit_pack::manifest::PackId;
use std::collections::BTreeSet;
use std::fmt;

/// Failure constructing a [`PackOrderGraph`].
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum OrderGraphError {
    /// Two layers declared the same [`PackId`].
    DuplicatePackId {
        /// Repeated pack identifier.
        pack: PackId,
    },
}

impl fmt::Display for OrderGraphError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::DuplicatePackId { pack } => {
                write!(f, "duplicate pack id `{pack}` in pack order graph")
            }
        }
    }
}

impl std::error::Error for OrderGraphError {}

/// Snapshot of active pack layers and their transitive ordering relations
/// (`requires`, `load_after`, `load_before`).
///
/// Layer `0` is always the root pack; overlays occupy `1..layer_count()`. Every
/// layer has a distinct [`PackId`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PackOrderGraph {
    packs: Vec<PackId>,
    /// For each layer `l`, all earlier overlay layers (`1..l`) that `l` is
    /// transitively ordered after.
    ancestors: Vec<BTreeSet<usize>>,
}

impl PackOrderGraph {
    /// Builds a [`PackOrderGraph`] directly from mounted `kit-pack` [`Content`],
    /// using authoritative [`Content::layer_id`] entries and rejecting duplicate
    /// pack IDs.
    ///
    /// # Errors
    ///
    /// Returns [`OrderGraphError::DuplicatePackId`] if two mounted layers share
    /// the same [`PackId`].
    pub fn from_content(content: &Content) -> Result<Self, OrderGraphError> {
        let count = content.layer_count();
        let mut packs = Vec::with_capacity(count);
        let mut seen = BTreeSet::new();
        for layer in 0..count {
            let id = content
                .layer_id(layer)
                .expect("layer < layer_count")
                .clone();
            if !seen.insert(id.clone()) {
                return Err(OrderGraphError::DuplicatePackId { pack: id });
            }
            packs.push(id);
        }
        let mut ancestors = vec![BTreeSet::new(); count];
        for (later, anc) in ancestors.iter_mut().enumerate().skip(1) {
            for earlier in 1..later {
                if content.is_ordered_after(later, earlier) {
                    anc.insert(earlier);
                }
            }
        }
        Ok(Self { packs, ancestors })
    }

    /// Builds a [`PackOrderGraph`] explicitly from unique `packs` (layer `0` is
    /// root) and direct `(later_layer, earlier_layer)` edges.
    ///
    /// Computes the exact transitive closure in a single ascending-layer pass
    /// (`O(V * (V + E))`) because every valid edge satisfies
    /// `0 < earlier < later < packs.len()`.
    ///
    /// # Errors
    ///
    /// Returns [`OrderGraphError::DuplicatePackId`] if any [`PackId`] appears
    /// more than once in `packs`.
    pub fn from_layers(
        packs: Vec<PackId>,
        edges: &[(usize, usize)],
    ) -> Result<Self, OrderGraphError> {
        let mut seen = BTreeSet::new();
        for pack in &packs {
            if !seen.insert(pack) {
                return Err(OrderGraphError::DuplicatePackId { pack: pack.clone() });
            }
        }

        let n = packs.len();
        let mut direct: Vec<Vec<usize>> = vec![Vec::new(); n];
        for &(later, earlier) in edges {
            if earlier > 0 && earlier < later && later < n {
                direct[later].push(earlier);
            }
        }

        let mut ancestors: Vec<BTreeSet<usize>> = vec![BTreeSet::new(); n];
        for later in 1..n {
            let mut acc = BTreeSet::new();
            for &earlier in &direct[later] {
                acc.insert(earlier);
                acc.extend(ancestors[earlier].iter().copied());
            }
            ancestors[later] = acc;
        }
        Ok(Self { packs, ancestors })
    }

    /// Number of active layers (root + overlays).
    #[must_use]
    pub fn layer_count(&self) -> usize {
        self.packs.len()
    }

    /// Returns the [`PackId`] at `layer`, or `None` if out of bounds.
    #[must_use]
    pub fn pack_id(&self, layer: usize) -> Option<&PackId> {
        self.packs.get(layer)
    }

    /// Returns `true` if `later_layer` is permitted to override `earlier_layer`:
    /// always `true` when `earlier_layer == 0` (overlays override the root),
    /// otherwise `true` iff `later_layer` is transitively ordered after
    /// `earlier_layer`.
    #[must_use]
    pub fn may_override(&self, later_layer: usize, earlier_layer: usize) -> bool {
        if later_layer <= earlier_layer || later_layer >= self.packs.len() {
            return false;
        }
        if earlier_layer == 0 {
            return true;
        }
        self.ancestors[later_layer].contains(&earlier_layer)
    }
}
