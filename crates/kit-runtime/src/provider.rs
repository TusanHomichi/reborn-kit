//! Replaceable named subsystem provider registry with zero-overhead native
//! defaults and pack-order conflict classification.

use crate::hooks::{MAX_HOOK_ID_BYTES, is_valid_slot_name};
use crate::order::PackOrderGraph;
use kit_pack::manifest::PackId;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::fmt;

/// Validated subsystem provider slot identifier (for example
/// `"ai.enemy_policy"`, `"battle.turn_order"`, `"playbook.caller"`).
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct ProviderSlotId(String);

impl ProviderSlotId {
    /// Validates and constructs a [`ProviderSlotId`].
    ///
    /// # Errors
    ///
    /// Returns [`ProviderError::InvalidId`] if outside
    /// `[a-z0-9_][a-z0-9_.-]*` or longer than [`MAX_HOOK_ID_BYTES`].
    pub fn new(raw: impl Into<String>) -> Result<Self, ProviderError> {
        let s = raw.into();
        if !is_valid_slot_name(&s) {
            return Err(ProviderError::InvalidId(s));
        }
        Ok(Self(s))
    }

    /// Borrowed identifier string.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl TryFrom<String> for ProviderSlotId {
    type Error = ProviderError;

    fn try_from(value: String) -> Result<Self, Self::Error> {
        Self::new(value)
    }
}

impl From<ProviderSlotId> for String {
    fn from(id: ProviderSlotId) -> Self {
        id.0
    }
}

impl fmt::Display for ProviderSlotId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// Provenance of the active provider for a [`ProviderSlotId`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProviderSource {
    /// Load-order layer (`0` = root, `1..` = overlay).
    pub layer: usize,
    /// Pack supplying the provider.
    pub pack: PackId,
    /// Provider name within `pack`.
    pub provider_id: String,
}

/// Resolved winning provider paired with its [`ProviderSource`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProviderRegistration<P> {
    /// Provenance of the provider.
    pub source: ProviderSource,
    /// Provider implementation (script, expression, WASM module, or trait object).
    pub provider: P,
}

/// Conflict when two unordered overlays both replace the same subsystem slot.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProviderConflict {
    /// Subsystem slot id.
    pub slot: ProviderSlotId,
    /// Earlier layer pack id.
    pub earlier_pack: PackId,
    /// Earlier provider id.
    pub earlier_provider: String,
    /// Later layer pack id.
    pub later_pack: PackId,
    /// Later provider id.
    pub later_provider: String,
}

impl fmt::Display for ProviderConflict {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "unordered provider conflict on slot `{}` between `{}` (`{}`) and `{}` (`{}`); declare `requires`, `load_after`, or `load_before` to order them",
            self.slot,
            self.earlier_pack,
            self.earlier_provider,
            self.later_pack,
            self.later_provider
        )
    }
}

/// Failure registering or resolving subsystem providers.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum ProviderError {
    /// Invalid slot or provider identifier.
    InvalidId(String),
    /// Layer index does not match [`PackOrderGraph::pack_id`].
    InvalidLayer {
        /// Supplied layer index.
        layer: usize,
        /// Supplied pack id.
        pack: PackId,
    },
    /// Same pack registered two providers for the same slot.
    DuplicateInPack {
        /// Subsystem slot id.
        slot: ProviderSlotId,
        /// Pack id.
        pack: PackId,
        /// First provider id.
        earlier_provider: String,
        /// Second provider id.
        later_provider: String,
    },
    /// Two unordered overlays registered providers for the same slot.
    UnorderedConflict(ProviderConflict),
}

impl fmt::Display for ProviderError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidId(id) => write!(f, "invalid provider identifier `{id}`"),
            Self::InvalidLayer { layer, pack } => {
                write!(f, "provider layer {layer} does not match pack `{pack}`")
            }
            Self::DuplicateInPack {
                slot,
                pack,
                earlier_provider,
                later_provider,
            } => write!(
                f,
                "pack `{pack}` registers duplicate provider on slot `{slot}` (`{earlier_provider}` and `{later_provider}`)"
            ),
            Self::UnorderedConflict(conflict) => conflict.fmt(f),
        }
    }
}

impl std::error::Error for ProviderError {}

#[derive(Debug)]
struct PendingProvider<P> {
    slot: ProviderSlotId,
    source: ProviderSource,
    seq: usize,
    provider: P,
}

/// Builder collecting subsystem provider registrations before resolving them
/// against a [`PackOrderGraph`].
#[derive(Debug)]
pub struct ProviderRegistryBuilder<P> {
    pending: Vec<PendingProvider<P>>,
}

impl<P> Default for ProviderRegistryBuilder<P> {
    fn default() -> Self {
        Self {
            pending: Vec::new(),
        }
    }
}

impl<P> ProviderRegistryBuilder<P> {
    /// Creates an empty builder.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Registers a pack's provider for `slot`.
    pub fn register(&mut self, slot: ProviderSlotId, source: ProviderSource, provider: P) {
        let seq = self.pending.len();
        self.pending.push(PendingProvider {
            slot,
            source,
            seq,
            provider,
        });
    }

    /// Resolves all registrations against `order`, collecting every error found.
    ///
    /// # Errors
    ///
    /// Every [`ProviderError`] across all slots.
    pub fn build(self, order: &PackOrderGraph) -> Result<ProviderRegistry<P>, Vec<ProviderError>> {
        let mut errors = Vec::new();
        let mut by_slot: BTreeMap<ProviderSlotId, Vec<PendingProvider<P>>> = BTreeMap::new();

        for item in self.pending {
            if item.source.provider_id.is_empty()
                || item.source.provider_id.len() > MAX_HOOK_ID_BYTES
            {
                errors.push(ProviderError::InvalidId(item.source.provider_id));
                continue;
            }
            if order.pack_id(item.source.layer) != Some(&item.source.pack) {
                errors.push(ProviderError::InvalidLayer {
                    layer: item.source.layer,
                    pack: item.source.pack,
                });
                continue;
            }
            by_slot.entry(item.slot.clone()).or_default().push(item);
        }

        let mut winners = BTreeMap::new();
        for (slot, mut items) in by_slot {
            items.sort_by(|a, b| {
                a.source
                    .layer
                    .cmp(&b.source.layer)
                    .then_with(|| a.seq.cmp(&b.seq))
            });
            let mut slot_ok = true;
            let mut deduped: Vec<PendingProvider<P>> = Vec::with_capacity(items.len());
            for item in items {
                if let Some(prev) = deduped.last()
                    && prev.source.layer == item.source.layer
                {
                    slot_ok = false;
                    errors.push(ProviderError::DuplicateInPack {
                        slot: slot.clone(),
                        pack: item.source.pack.clone(),
                        earlier_provider: prev.source.provider_id.clone(),
                        later_provider: item.source.provider_id.clone(),
                    });
                    continue;
                }
                deduped.push(item);
            }

            let overlay_indices: Vec<usize> = deduped
                .iter()
                .enumerate()
                .filter_map(|(i, item)| (item.source.layer > 0).then_some(i))
                .collect();
            for pair in overlay_indices.windows(2) {
                let earlier = &deduped[pair[0]];
                let later = &deduped[pair[1]];
                if !order.may_override(later.source.layer, earlier.source.layer) {
                    slot_ok = false;
                    errors.push(ProviderError::UnorderedConflict(ProviderConflict {
                        slot: slot.clone(),
                        earlier_pack: earlier.source.pack.clone(),
                        earlier_provider: earlier.source.provider_id.clone(),
                        later_pack: later.source.pack.clone(),
                        later_provider: later.source.provider_id.clone(),
                    }));
                }
            }

            if slot_ok && let Some(winner) = deduped.pop() {
                winners.insert(
                    slot,
                    ProviderRegistration {
                        source: winner.source,
                        provider: winner.provider,
                    },
                );
            }
        }

        if !errors.is_empty() {
            return Err(errors);
        }
        Ok(ProviderRegistry { winners })
    }
}

/// Resolved registry of replaceable subsystem providers.
///
/// Absent slots return `None`, allowing adopting games to invoke their native
/// compiled Rust default directly with zero dispatch overhead.
#[derive(Debug)]
pub struct ProviderRegistry<P> {
    winners: BTreeMap<ProviderSlotId, ProviderRegistration<P>>,
}

impl<P> Default for ProviderRegistry<P> {
    fn default() -> Self {
        Self {
            winners: BTreeMap::new(),
        }
    }
}

impl<P> ProviderRegistry<P> {
    /// Empty registry (every slot uses its native Rust default).
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Builder for collecting and validating provider overrides.
    #[must_use]
    pub fn builder() -> ProviderRegistryBuilder<P> {
        ProviderRegistryBuilder::new()
    }

    /// Active winning provider for `slot`, or `None` if unoverridden.
    #[must_use]
    pub fn get(&self, slot: &ProviderSlotId) -> Option<&ProviderRegistration<P>> {
        self.winners.get(slot)
    }

    /// Number of overridden subsystem slots.
    #[must_use]
    pub fn len(&self) -> usize {
        self.winners.len()
    }

    /// Whether no subsystem slots were overridden.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.winners.is_empty()
    }

    /// Iterates over all overridden `(slot, registration)` pairs in sorted order.
    pub fn iter(&self) -> impl Iterator<Item = (&ProviderSlotId, &ProviderRegistration<P>)> {
        self.winners.iter()
    }
}
