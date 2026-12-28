//! Five-phase deterministic mod hook registry (`Observe`, `Before`, `Replace`,
//! `After`, `Register`) with pack-order conflict classification.

use crate::order::PackOrderGraph;
use kit_pack::manifest::PackId;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::fmt;

/// Maximum byte length of a [`HookId`] or handler identifier.
pub const MAX_HOOK_ID_BYTES: usize = 128;

/// Validated hook point identifier (for example `"battle.damage"` or
/// `"play.select"`), restricted to lowercase ASCII `[a-z0-9_][a-z0-9_.-]*`.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct HookId(String);

impl HookId {
    /// Validates and constructs a [`HookId`].
    ///
    /// # Errors
    ///
    /// Returns [`HookError::InvalidId`] if empty, longer than
    /// [`MAX_HOOK_ID_BYTES`], or outside `[a-z0-9_][a-z0-9_.-]*`.
    pub fn new(raw: impl Into<String>) -> Result<Self, HookError> {
        let s = raw.into();
        if !is_valid_slot_name(&s) {
            return Err(HookError::InvalidId(s));
        }
        Ok(Self(s))
    }

    /// Borrowed identifier string.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl TryFrom<String> for HookId {
    type Error = HookError;

    fn try_from(value: String) -> Result<Self, Self::Error> {
        Self::new(value)
    }
}

impl From<HookId> for String {
    fn from(id: HookId) -> Self {
        id.0
    }
}

impl fmt::Display for HookId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

pub(crate) fn is_valid_slot_name(s: &str) -> bool {
    let bytes = s.as_bytes();
    if bytes.is_empty() || bytes.len() > MAX_HOOK_ID_BYTES {
        return false;
    }
    let first = bytes[0];
    if !(first.is_ascii_lowercase() || first.is_ascii_digit() || first == b'_') {
        return false;
    }
    bytes[1..]
        .iter()
        .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(*b, b'_' | b'.' | b'-'))
}

/// Execution phase for a hook handler.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HookPhase {
    /// Pure read-only telemetry / trigger inspection (no state mutation).
    Observe,
    /// Pre-action interceptor that may adjust parameters or veto execution.
    Before,
    /// Exclusive replacement of the default action implementation (conflict-checked
    /// across unordered overlays just like `kit-pack` provenance).
    Replace,
    /// Post-action observer/handler receiving the outcome to queue follow-up commands.
    After,
    /// Startup / mount-time dynamic registration phase.
    Register,
}

impl fmt::Display for HookPhase {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Observe => "observe",
            Self::Before => "before",
            Self::Replace => "replace",
            Self::After => "after",
            Self::Register => "register",
        })
    }
}

/// Provenance and deterministic ordering metadata for one registered hook.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HookMeta {
    /// Load-order layer index (`0` = root, `1..` = overlays).
    pub layer: usize,
    /// Pack that registered this hook.
    pub pack: PackId,
    /// Human/author identifier of the handler within `pack`.
    pub handler_id: String,
    /// Execution phase.
    pub phase: HookPhase,
    /// Higher priority runs earlier for non-`Replace` phases; ties break by
    /// ascending `(layer, registration_order)`.
    pub priority: i32,
}

/// One registered hook handler paired with its [`HookMeta`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HookRegistration<H> {
    /// Provenance and ordering metadata.
    pub meta: HookMeta,
    /// Caller-supplied handler payload (script handle, formula, callback, WASM ref).
    pub handler: H,
}

/// Conflict detected when two packs register exclusive [`HookPhase::Replace`]
/// handlers on the same [`HookId`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HookConflict {
    /// Hook point identifier.
    pub hook: HookId,
    /// Earlier layer pack id.
    pub earlier_pack: PackId,
    /// Earlier handler id.
    pub earlier_handler: String,
    /// Later layer pack id.
    pub later_pack: PackId,
    /// Later handler id.
    pub later_handler: String,
}

impl fmt::Display for HookConflict {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "unordered `replace` hook conflict on `{}` between `{}` (`{}`) and `{}` (`{}`); declare `requires`, `load_after`, or `load_before` to order them",
            self.hook, self.earlier_pack, self.earlier_handler, self.later_pack, self.later_handler
        )
    }
}

/// Errors registering or finalizing hooks in a [`HookRegistry`].
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum HookError {
    /// Invalid [`HookId`] or handler identifier.
    InvalidId(String),
    /// Layer index is out of bounds or disagrees with `PackOrderGraph::pack_id`.
    InvalidLayer {
        /// Supplied layer index.
        layer: usize,
        /// Supplied pack id.
        pack: PackId,
    },
    /// One pack registered two [`HookPhase::Replace`] handlers on the same hook.
    DuplicateReplaceInPack {
        /// Hook point identifier.
        hook: HookId,
        /// Pack id.
        pack: PackId,
        /// First handler id.
        earlier_handler: String,
        /// Second handler id.
        later_handler: String,
    },
    /// Two unordered overlays registered [`HookPhase::Replace`] on the same hook.
    UnorderedReplaceConflict(HookConflict),
}

impl fmt::Display for HookError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidId(id) => write!(f, "invalid hook identifier `{id}`"),
            Self::InvalidLayer { layer, pack } => {
                write!(f, "hook layer {layer} does not match pack `{pack}`")
            }
            Self::DuplicateReplaceInPack {
                hook,
                pack,
                earlier_handler,
                later_handler,
            } => write!(
                f,
                "pack `{pack}` registers duplicate `replace` hook on `{hook}` (`{earlier_handler}` and `{later_handler}`)"
            ),
            Self::UnorderedReplaceConflict(conflict) => conflict.fmt(f),
        }
    }
}

impl std::error::Error for HookError {}

#[derive(Debug)]
struct PendingHook<H> {
    hook: HookId,
    meta: HookMeta,
    seq: usize,
    handler: H,
}

/// Builder that collects hook registrations and resolves them against a
/// [`PackOrderGraph`] into an immutable, deterministically ordered
/// [`HookRegistry`].
#[derive(Debug)]
pub struct HookRegistryBuilder<H> {
    pending: Vec<PendingHook<H>>,
}

impl<H> Default for HookRegistryBuilder<H> {
    fn default() -> Self {
        Self {
            pending: Vec::new(),
        }
    }
}

impl<H> HookRegistryBuilder<H> {
    /// Creates an empty builder.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Queues one hook registration for validation in [`Self::build`].
    pub fn register(&mut self, hook: HookId, meta: HookMeta, handler: H) {
        let seq = self.pending.len();
        self.pending.push(PendingHook {
            hook,
            meta,
            seq,
            handler,
        });
    }

    /// Validates all registrations against `order` (collecting every error found)
    /// and produces a deterministically ordered [`HookRegistry`].
    ///
    /// - Non-`Replace` phases (`Observe`, `Before`, `After`, `Register`) are
    ///   ordered by `(descending priority, ascending layer, ascending registration_order)`.
    /// - `Replace` hooks reject intra-pack duplicates and unordered-overlay
    ///   conflicts; when valid, the highest layer wins cleanly.
    ///
    /// # Errors
    ///
    /// Every [`HookError`] discovered across all hooks.
    pub fn build(self, order: &PackOrderGraph) -> Result<HookRegistry<H>, Vec<HookError>> {
        let mut errors = Vec::new();
        let mut by_hook: BTreeMap<HookId, Vec<PendingHook<H>>> = BTreeMap::new();

        for item in self.pending {
            if item.meta.handler_id.is_empty() || item.meta.handler_id.len() > MAX_HOOK_ID_BYTES {
                errors.push(HookError::InvalidId(item.meta.handler_id));
                continue;
            }
            if order.pack_id(item.meta.layer) != Some(&item.meta.pack) {
                errors.push(HookError::InvalidLayer {
                    layer: item.meta.layer,
                    pack: item.meta.pack,
                });
                continue;
            }
            by_hook.entry(item.hook.clone()).or_default().push(item);
        }

        let mut slots: BTreeMap<HookId, HookSlot<H>> = BTreeMap::new();
        for (hook_id, items) in by_hook {
            let mut observe = Vec::new();
            let mut before = Vec::new();
            let mut replace = Vec::new();
            let mut after = Vec::new();
            let mut register = Vec::new();

            for item in items {
                match item.meta.phase {
                    HookPhase::Observe => observe.push(item),
                    HookPhase::Before => before.push(item),
                    HookPhase::Replace => replace.push(item),
                    HookPhase::After => after.push(item),
                    HookPhase::Register => register.push(item),
                }
            }

            let sort_phase = |list: &mut Vec<PendingHook<H>>| {
                list.sort_by(|a, b| {
                    b.meta
                        .priority
                        .cmp(&a.meta.priority)
                        .then_with(|| a.meta.layer.cmp(&b.meta.layer))
                        .then_with(|| a.seq.cmp(&b.seq))
                });
            };
            sort_phase(&mut observe);
            sort_phase(&mut before);
            sort_phase(&mut after);
            sort_phase(&mut register);

            // Classify `Replace` claims in ascending layer order.
            replace.sort_by(|a, b| {
                a.meta
                    .layer
                    .cmp(&b.meta.layer)
                    .then_with(|| a.seq.cmp(&b.seq))
            });
            let mut replace_ok = true;
            let mut deduped: Vec<PendingHook<H>> = Vec::with_capacity(replace.len());
            for item in replace {
                if let Some(prev) = deduped.last()
                    && prev.meta.layer == item.meta.layer
                {
                    replace_ok = false;
                    errors.push(HookError::DuplicateReplaceInPack {
                        hook: hook_id.clone(),
                        pack: item.meta.pack.clone(),
                        earlier_handler: prev.meta.handler_id.clone(),
                        later_handler: item.meta.handler_id.clone(),
                    });
                    continue;
                }
                deduped.push(item);
            }

            // Check every adjacent overlay pair against `order.may_override`.
            let overlay_indices: Vec<usize> = deduped
                .iter()
                .enumerate()
                .filter_map(|(i, item)| (item.meta.layer > 0).then_some(i))
                .collect();
            for pair in overlay_indices.windows(2) {
                let earlier = &deduped[pair[0]];
                let later = &deduped[pair[1]];
                if !order.may_override(later.meta.layer, earlier.meta.layer) {
                    replace_ok = false;
                    errors.push(HookError::UnorderedReplaceConflict(HookConflict {
                        hook: hook_id.clone(),
                        earlier_pack: earlier.meta.pack.clone(),
                        earlier_handler: earlier.meta.handler_id.clone(),
                        later_pack: later.meta.pack.clone(),
                        later_handler: later.meta.handler_id.clone(),
                    }));
                }
            }

            let winning_replace = if replace_ok {
                deduped.pop().map(|p| HookRegistration {
                    meta: p.meta,
                    handler: p.handler,
                })
            } else {
                None
            };

            let finish = |list: Vec<PendingHook<H>>| -> Vec<HookRegistration<H>> {
                list.into_iter()
                    .map(|p| HookRegistration {
                        meta: p.meta,
                        handler: p.handler,
                    })
                    .collect()
            };

            slots.insert(
                hook_id,
                HookSlot {
                    observe: finish(observe),
                    before: finish(before),
                    replace: winning_replace,
                    after: finish(after),
                    register: finish(register),
                },
            );
        }

        if !errors.is_empty() {
            return Err(errors);
        }
        Ok(HookRegistry { slots })
    }
}

#[derive(Debug)]
struct HookSlot<H> {
    observe: Vec<HookRegistration<H>>,
    before: Vec<HookRegistration<H>>,
    replace: Option<HookRegistration<H>>,
    after: Vec<HookRegistration<H>>,
    register: Vec<HookRegistration<H>>,
}

/// Immutable, validated, deterministically ordered 5-phase hook registry.
#[derive(Debug)]
pub struct HookRegistry<H> {
    slots: BTreeMap<HookId, HookSlot<H>>,
}

impl<H> Default for HookRegistry<H> {
    fn default() -> Self {
        Self {
            slots: BTreeMap::new(),
        }
    }
}

impl<H> HookRegistry<H> {
    /// Creates an empty registry.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Creates a [`HookRegistryBuilder`] for assembling a validated registry.
    #[must_use]
    pub fn builder() -> HookRegistryBuilder<H> {
        HookRegistryBuilder::new()
    }

    /// Handlers registered in `phase` for `hook` (in deterministic execution order).
    ///
    /// For [`HookPhase::Replace`], returns at most 1 element (use
    /// [`Self::replace_for`] for direct `Option` access).
    #[must_use]
    pub fn handlers(&self, hook: &HookId, phase: HookPhase) -> &[HookRegistration<H>] {
        let Some(slot) = self.slots.get(hook) else {
            return &[];
        };
        match phase {
            HookPhase::Observe => &slot.observe,
            HookPhase::Before => &slot.before,
            HookPhase::Replace => slot.replace.as_slice(),
            HookPhase::After => &slot.after,
            HookPhase::Register => &slot.register,
        }
    }

    /// Winning [`HookPhase::Replace`] handler for `hook`, or `None` when the
    /// game's compiled Rust default should run directly.
    #[must_use]
    pub fn replace_for(&self, hook: &HookId) -> Option<&HookRegistration<H>> {
        self.slots.get(hook).and_then(|s| s.replace.as_ref())
    }

    /// All hook IDs that have at least one registered handler.
    pub fn hook_ids(&self) -> impl Iterator<Item = &HookId> {
        self.slots.keys()
    }
}
