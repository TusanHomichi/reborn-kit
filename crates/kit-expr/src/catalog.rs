//! Named formula slot catalogs for game-owned rules with zero-overhead native
//! defaults.
//!
//! A game declares its overrideable formula slots once in a [`FormulaCatalog`].
//! A pack supplies optional expression strings keyed by slot id (for example in
//! a `rules.json` document managed by `kit-pack`, inheriting provenance,
//! conflicts, and pack blame). Unoverridden slots remain `None`, letting the
//! game execute its compiled Rust default with zero VM overhead.

use crate::compiler::{CompileLimits, Program, compile};
use crate::error::CompileError;
use crate::ty::{HostRegistry, Signature};
use kit_diag::suggest::closest;
use std::collections::BTreeMap;
use std::fmt;

/// Specification of one named formula slot a game exposes to mods.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SlotSpec {
    /// Stable slot name (for example `"battle.physical_damage"`).
    pub id: String,
    /// Input/output signature required of any override expression.
    pub signature: Signature,
    /// Optional per-slot host function registry.
    pub hosts: HostRegistry,
}

/// Game-declared registry of all overrideable formula slots.
#[derive(Debug, Clone, Default)]
pub struct FormulaCatalog {
    slots: BTreeMap<String, SlotSpec>,
}

/// Failure validating or compiling a pack's formula overrides against a
/// [`FormulaCatalog`].
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum SlotOverrideError {
    /// Pack named a formula slot the game does not declare.
    UnknownSlot {
        /// Slot id written in the pack.
        slot: String,
        /// Closest declared slot id, if any.
        suggestion: Option<String>,
    },
    /// Expression for a declared slot failed to compile.
    Compile {
        /// Slot id.
        slot: String,
        /// Located compile error.
        error: CompileError,
    },
}

impl SlotOverrideError {
    /// Name of the formula slot that failed.
    #[must_use]
    pub fn slot(&self) -> &str {
        match self {
            Self::UnknownSlot { slot, .. } | Self::Compile { slot, .. } => slot.as_str(),
        }
    }
}

impl fmt::Display for SlotOverrideError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::UnknownSlot { slot, suggestion } => match suggestion {
                Some(hint) => write!(f, "unknown formula slot `{slot}` (did you mean `{hint}`?)"),
                None => write!(f, "unknown formula slot `{slot}`"),
            },
            Self::Compile { slot, error } => {
                write!(f, "formula slot `{slot}`: {error}")
            }
        }
    }
}

impl std::error::Error for SlotOverrideError {}

/// Compiled formula overrides keyed by slot id; absent slots use the game's
/// compiled Rust default.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CompiledOverrides {
    programs: BTreeMap<String, Program>,
}

impl CompiledOverrides {
    /// Looks up the compiled override for `slot`, or `None` when the pack did
    /// not override it (use native Rust default).
    #[must_use]
    pub fn get(&self, slot: &str) -> Option<&Program> {
        self.programs.get(slot)
    }

    /// Whether any formula slot was overridden.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.programs.is_empty()
    }

    /// Number of overridden formula slots.
    #[must_use]
    pub fn len(&self) -> usize {
        self.programs.len()
    }
}

impl FormulaCatalog {
    /// Creates an empty catalog.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Registers a named formula slot.
    ///
    /// # Panics
    ///
    /// Panics if `id` was already registered.
    pub fn register(&mut self, id: impl Into<String>, signature: Signature, hosts: HostRegistry) {
        let id = id.into();
        assert!(
            !self.slots.contains_key(&id),
            "duplicate formula slot `{id}`"
        );
        self.slots.insert(
            id.clone(),
            SlotSpec {
                id,
                signature,
                hosts,
            },
        );
    }

    /// All declared slot specifications, sorted by slot id.
    #[must_use]
    pub fn slots(&self) -> &BTreeMap<String, SlotSpec> {
        &self.slots
    }

    /// Compiles every override in `overrides`, collecting ALL errors across all
    /// slots in one pass.
    ///
    /// # Errors
    ///
    /// All unknown-slot and expression compilation errors found.
    pub fn compile_overrides(
        &self,
        overrides: &BTreeMap<String, String>,
        limits: &CompileLimits,
    ) -> Result<CompiledOverrides, Vec<SlotOverrideError>> {
        let mut programs = BTreeMap::new();
        let mut errors = Vec::new();

        for (slot, expr_src) in overrides {
            let Some(spec) = self.slots.get(slot) else {
                let suggestion =
                    closest(slot, self.slots.keys().map(String::as_str)).map(str::to_owned);
                errors.push(SlotOverrideError::UnknownSlot {
                    slot: slot.clone(),
                    suggestion,
                });
                continue;
            };
            match compile(expr_src, &spec.signature, &spec.hosts, limits) {
                Ok(program) => {
                    programs.insert(slot.clone(), program);
                }
                Err(error) => {
                    errors.push(SlotOverrideError::Compile {
                        slot: slot.clone(),
                        error,
                    });
                }
            }
        }

        if !errors.is_empty() {
            return Err(errors);
        }
        Ok(CompiledOverrides { programs })
    }
}
