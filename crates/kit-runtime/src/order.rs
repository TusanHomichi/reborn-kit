//! Pack load-order graph used to classify exclusive hook and provider overrides.

use kit_pack::Content;
use kit_pack::manifest::PackId;
use std::collections::BTreeSet;

/// Snapshot of active pack layers and their transitive ordering relations
/// (`requires`, `load_after`, `load_before`).
///
/// Layer `0` is always the root pack; overlays occupy `1..layer_count()`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PackOrderGraph {
    packs: Vec<PackId>,
    /// Pairs `(later_layer, earlier_layer)` where `later_layer` is explicitly
    /// or transitively ordered after `earlier_layer`.
    ordered_after: BTreeSet<(usize, usize)>,
}

impl PackOrderGraph {
    /// Builds a [`PackOrderGraph`] directly from mounted `kit-pack` [`Content`].
    #[must_use]
    pub fn from_content(content: &Content) -> Self {
        let packs: Vec<PackId> = content.packs.iter().map(|p| p.id.clone()).collect();
        let mut ordered_after = BTreeSet::new();
        for later in 1..packs.len() {
            for earlier in 1..later {
                if content.is_ordered_after(later, earlier) {
                    ordered_after.insert((later, earlier));
                }
            }
        }
        Self {
            packs,
            ordered_after,
        }
    }

    /// Builds a [`PackOrderGraph`] explicitly from `packs` (layer `0` is root)
    /// and direct/transitive `(later_layer, earlier_layer)` edges.
    ///
    /// Transitive closure is computed automatically over edges with
    /// `0 < earlier < later < packs.len()`.
    #[must_use]
    pub fn from_layers(packs: Vec<PackId>, edges: &[(usize, usize)]) -> Self {
        let n = packs.len();
        let mut ordered_after = BTreeSet::new();
        for &(later, earlier) in edges {
            if earlier > 0 && earlier < later && later < n {
                ordered_after.insert((later, earlier));
            }
        }
        // Compute transitive closure (small N: active pack stack).
        let mut changed = true;
        while changed {
            changed = false;
            let current: Vec<(usize, usize)> = ordered_after.iter().copied().collect();
            for &(c, b) in &current {
                for &(b2, a) in &current {
                    if b == b2 && ordered_after.insert((c, a)) {
                        changed = true;
                    }
                }
            }
        }
        Self {
            packs,
            ordered_after,
        }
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
        self.ordered_after.contains(&(later_layer, earlier_layer))
    }
}
