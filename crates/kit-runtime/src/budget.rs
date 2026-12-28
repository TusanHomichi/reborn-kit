//! Deterministic per-event execution budgets and unwind-safe reentrancy guards.

use crate::commands::{CapabilitySet, CommandBuffer, CommandError, CommandPolicy};
use kit_pack::manifest::PackId;
use std::fmt;

/// Deterministic bounds for one event dispatch cycle.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RuntimeBudget {
    /// Maximum number of hook handlers invoked during one event dispatch.
    pub max_hooks_per_event: usize,
    /// Maximum nested event dispatch depth (prevents infinite hook reentrancy).
    pub max_reentry_depth: usize,
    /// Maximum commands a single event dispatch may queue in a command buffer.
    pub max_commands_per_event: usize,
}

impl Default for RuntimeBudget {
    fn default() -> Self {
        Self {
            max_hooks_per_event: 256,
            max_reentry_depth: 8,
            max_commands_per_event: 256,
        }
    }
}

/// Failure when runtime dispatch exceeds a configured [`RuntimeBudget`].
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum RuntimeBudgetError {
    /// Event dispatch invoked more handlers than `max_hooks_per_event`.
    TooManyHooks {
        /// Configured limit.
        limit: usize,
    },
    /// Nested event dispatch exceeded `max_reentry_depth`.
    ReentryLimitExceeded {
        /// Configured maximum depth.
        limit: usize,
    },
    /// Event dispatch queued more commands than `max_commands_per_event`.
    TooManyCommands {
        /// Configured maximum commands per event.
        limit: usize,
    },
}

impl fmt::Display for RuntimeBudgetError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::TooManyHooks { limit } => {
                write!(f, "event dispatch exceeded limit of {limit} hook handlers")
            }
            Self::ReentryLimitExceeded { limit } => {
                write!(f, "event reentrancy exceeded depth limit of {limit}")
            }
            Self::TooManyCommands { limit } => {
                write!(f, "event dispatch exceeded limit of {limit} commands")
            }
        }
    }
}

impl std::error::Error for RuntimeBudgetError {}

struct DepthGuard<'a> {
    depth: &'a mut usize,
}

impl Drop for DepthGuard<'_> {
    fn drop(&mut self) {
        *self.depth = self.depth.saturating_sub(1);
    }
}

/// Scoped dispatch handle passed into [`DispatchTracker::enter`] callbacks.
///
/// Tracks hook invocations for the current event against
/// [`RuntimeBudget::max_hooks_per_event`] and opens nested dispatch frames
/// without exposing the outer tracker's depth counter to direct replacement.
#[derive(Debug)]
pub struct DispatchScope<'a> {
    depth: &'a mut usize,
    budget: RuntimeBudget,
    hooks_used: usize,
    commands_used: usize,
}

impl DispatchScope<'_> {
    /// Current nesting depth (`>= 1`).
    #[must_use]
    pub fn depth(&self) -> usize {
        *self.depth
    }

    /// Number of hook handlers charged so far in this event scope.
    #[must_use]
    pub const fn hooks_used(&self) -> usize {
        self.hooks_used
    }

    /// Number of commands charged so far in this event scope.
    #[must_use]
    pub const fn commands_used(&self) -> usize {
        self.commands_used
    }

    /// Charges one hook handler execution against
    /// [`RuntimeBudget::max_hooks_per_event`].
    ///
    /// # Errors
    ///
    /// Returns [`RuntimeBudgetError::TooManyHooks`] when the limit would be
    /// exceeded.
    pub fn record_hook(&mut self) -> Result<(), RuntimeBudgetError> {
        let next = self.hooks_used.saturating_add(1);
        if next > self.budget.max_hooks_per_event {
            return Err(RuntimeBudgetError::TooManyHooks {
                limit: self.budget.max_hooks_per_event,
            });
        }
        self.hooks_used = next;
        Ok(())
    }

    /// Charges one queued command against
    /// [`RuntimeBudget::max_commands_per_event`].
    ///
    /// # Errors
    ///
    /// Returns [`RuntimeBudgetError::TooManyCommands`] when the limit would be
    /// exceeded.
    pub fn record_command(&mut self) -> Result<(), RuntimeBudgetError> {
        let next = self.commands_used.saturating_add(1);
        if next > self.budget.max_commands_per_event {
            return Err(RuntimeBudgetError::TooManyCommands {
                limit: self.budget.max_commands_per_event,
            });
        }
        self.commands_used = next;
        Ok(())
    }

    /// Pushes `command` into `buffer` while enforcing
    /// [`RuntimeBudget::max_commands_per_event`] for this event scope.
    ///
    /// If `buffer.push` rejects the command (e.g. missing capability or foreign
    /// namespace), the per-event command counter is not incremented.
    ///
    /// # Errors
    ///
    /// Returns [`CommandError::EventLimitExceeded`] if this event scope has
    /// already queued `max_commands_per_event` commands, or any [`CommandError`]
    /// produced by [`CommandBuffer::push`].
    pub fn push_command<C: CommandPolicy>(
        &mut self,
        buffer: &mut CommandBuffer<C>,
        layer: usize,
        pack: &PackId,
        granted: &CapabilitySet,
        command: C,
    ) -> Result<(), CommandError> {
        let next = self.commands_used.saturating_add(1);
        if next > self.budget.max_commands_per_event {
            return Err(CommandError::EventLimitExceeded {
                limit: self.budget.max_commands_per_event,
            });
        }
        buffer.push(layer, pack, granted, command)?;
        self.commands_used = next;
        Ok(())
    }

    /// Enters a nested event dispatch frame under the same [`RuntimeBudget`],
    /// restoring depth even if `f` panics.
    ///
    /// # Errors
    ///
    /// Returns [`RuntimeBudgetError::ReentryLimitExceeded`] if nesting exceeds
    /// `max_reentry_depth`.
    pub fn enter_nested<T>(
        &mut self,
        f: impl FnOnce(&mut DispatchScope<'_>) -> T,
    ) -> Result<T, RuntimeBudgetError> {
        enter_depth(self.depth, self.budget, f)
    }
}

fn enter_depth<T>(
    depth: &mut usize,
    budget: RuntimeBudget,
    f: impl FnOnce(&mut DispatchScope<'_>) -> T,
) -> Result<T, RuntimeBudgetError> {
    let next = depth.saturating_add(1);
    if next > budget.max_reentry_depth {
        return Err(RuntimeBudgetError::ReentryLimitExceeded {
            limit: budget.max_reentry_depth,
        });
    }
    *depth = next;
    let guard = DepthGuard { depth };
    let mut scope = DispatchScope {
        depth: guard.depth,
        budget,
        hooks_used: 0,
        commands_used: 0,
    };
    Ok(f(&mut scope))
}

/// Tracks active hook dispatch depth to reject infinite reentrant loops.
///
/// Unwind-safe: if a callback panics and the caller catches the unwind, the
/// active depth is automatically restored.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct DispatchTracker {
    depth: usize,
}

impl DispatchTracker {
    /// Creates a fresh tracker at depth 0.
    #[must_use]
    pub const fn new() -> Self {
        Self { depth: 0 }
    }

    /// Current active nesting depth.
    #[must_use]
    pub const fn depth(&self) -> usize {
        self.depth
    }

    /// Runs `f` inside one nested event dispatch frame, failing closed if
    /// `depth + 1 > budget.max_reentry_depth` and restoring depth on unwind.
    ///
    /// # Errors
    ///
    /// Returns [`RuntimeBudgetError::ReentryLimitExceeded`] if nesting exceeds
    /// `budget.max_reentry_depth`.
    pub fn enter<T>(
        &mut self,
        budget: RuntimeBudget,
        f: impl FnOnce(&mut DispatchScope<'_>) -> T,
    ) -> Result<T, RuntimeBudgetError> {
        enter_depth(&mut self.depth, budget, f)
    }
}
