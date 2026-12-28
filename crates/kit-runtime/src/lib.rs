//! Deterministic mod runtime composition: 5-phase event hooks, replaceable
//! subsystem providers, and capability-gated command buffers.
//!
//! `kit-runtime` is strictly game-agnostic. Adopting engines supply their own
//! hook payload types, provider trait objects, and command enums while sharing:
//!
//! - **Ordering & conflict classification ([`PackOrderGraph`]):** reuses
//!   `kit-pack`'s transitive `requires` / `load_after` / `load_before` order so
//!   unordered overlays registering conflicting `Replace` hooks or exclusive
//!   subsystem providers are refused cleanly at mount time.
//! - **5-phase hook pipeline ([`HookRegistry`]):** `Observe`, `Before`,
//!   `Replace`, `After`, and `Register`, sorted deterministically with zero
//!   hash-map iteration nondeterminism.
//! - **Replaceable subsystem providers ([`ProviderRegistry`]):** games keep
//!   compiled Rust defaults at zero overhead when no mod replaces a slot, and
//!   resolve mod overrides deterministically when one does.
//! - **Capability-gated command buffers ([`CommandBuffer`]):** mods emit typed
//!   commands validated against granted capabilities, `<pack_id>:` state-key
//!   namespace ownership (`kit-state`), and bounded per-tick limits before the
//!   game commits them atomically.

#![forbid(unsafe_code)]
#![warn(missing_docs)]

pub mod budget;
pub mod commands;
pub mod hooks;
pub mod order;
pub mod provider;

pub use budget::{DispatchScope, DispatchTracker, RuntimeBudget, RuntimeBudgetError};
pub use commands::{CapabilitySet, CommandBuffer, CommandEnvelope, CommandError, CommandPolicy};
pub use hooks::{
    HookConflict, HookError, HookId, HookMeta, HookPhase, HookRegistration, HookRegistry,
};
pub use order::{OrderGraphError, PackOrderGraph};
pub use provider::{
    ProviderConflict, ProviderError, ProviderRegistration, ProviderRegistry, ProviderSlotId,
    ProviderSource,
};
