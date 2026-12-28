//! Deterministic per-event execution budgets and reentrancy guards.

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
        }
    }
}

impl std::error::Error for RuntimeBudgetError {}

/// Tracks active hook dispatch depth to reject infinite reentrant loops.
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
    /// `depth + 1 > budget.max_reentry_depth`.
    ///
    /// # Errors
    ///
    /// Returns [`RuntimeBudgetError::ReentryLimitExceeded`] if nesting exceeds
    /// `budget.max_reentry_depth`.
    pub fn enter<T>(
        &mut self,
        budget: RuntimeBudget,
        f: impl FnOnce(&mut Self) -> T,
    ) -> Result<T, RuntimeBudgetError> {
        let next = self.depth.saturating_add(1);
        if next > budget.max_reentry_depth {
            return Err(RuntimeBudgetError::ReentryLimitExceeded {
                limit: budget.max_reentry_depth,
            });
        }
        self.depth = next;
        let out = f(self);
        self.depth -= 1;
        Ok(out)
    }
}
