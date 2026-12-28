//! Deterministic cooperative multi-coroutine scheduler with shared per-tick
//! budgets and per-coroutine fault isolation.

use crate::ir::{ScriptLimits, ScriptProgram};
use crate::val::ScriptVal;
use crate::vm::{ScriptBudget, ScriptError, ScriptHost, ScriptVm, VmState, VmYield, WaitReason};
use kit_pack::manifest::PackId;
use std::collections::BTreeMap;
use std::fmt;
use std::sync::Arc;

/// Monotonic, deterministic coroutine identifier.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct CoroutineId(pub u64);

impl fmt::Display for CoroutineId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "coro#{}", self.0)
    }
}

/// Capacity limits for a [`ScriptScheduler`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SchedulerLimits {
    /// Maximum live coroutines simultaneously tracked.
    pub max_coroutines: usize,
    /// Per-program static validation limits.
    pub program: ScriptLimits,
}

impl Default for SchedulerLimits {
    fn default() -> Self {
        Self {
            max_coroutines: 64,
            program: ScriptLimits::default(),
        }
    }
}

/// Shared per-tick execution budget across all active coroutines.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SchedulerBudget {
    /// Total step budget shared across EVERY coroutine ticked in one frame.
    pub max_total_steps_per_tick: u32,
    /// Per-coroutine stack, call-depth, and string bounds (its `max_steps_per_tick`
    /// is also capped by the remaining shared tick budget).
    pub coroutine: ScriptBudget,
}

impl Default for SchedulerBudget {
    fn default() -> Self {
        Self {
            max_total_steps_per_tick: 16_384,
            coroutine: ScriptBudget::default(),
        }
    }
}

/// Failure spawning or resuming a coroutine in [`ScriptScheduler`].
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum SchedulerError {
    /// Scheduler reached `max_coroutines`.
    TooManyCoroutines {
        /// Configured limit.
        limit: usize,
    },
    /// Monotonic coroutine ID counter exhausted.
    IdSpaceExhausted,
    /// Unknown coroutine ID.
    UnknownCoroutine(CoroutineId),
    /// Underlying VM validation or runtime error.
    Script(ScriptError),
}

impl fmt::Display for SchedulerError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::TooManyCoroutines { limit } => {
                write!(f, "script scheduler full (limit {limit} active coroutines)")
            }
            Self::IdSpaceExhausted => f.write_str("coroutine ID counter exhausted"),
            Self::UnknownCoroutine(id) => write!(f, "unknown coroutine `{id}`"),
            Self::Script(err) => err.fmt(f),
        }
    }
}

impl std::error::Error for SchedulerError {}

/// Deterministic summary of one [`ScriptScheduler::tick_all`] step.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct TickReport {
    /// Coroutines that completed cleanly during this tick `(id, owner_pack, return_val)`.
    pub completed: Vec<(CoroutineId, PackId, ScriptVal)>,
    /// Coroutines that faulted and were removed during this tick `(id, owner_pack, error)`.
    pub faulted: Vec<(CoroutineId, PackId, ScriptError)>,
    /// Total VM steps consumed across all coroutines during this tick.
    pub steps_used: u32,
}

#[derive(Debug)]
struct Entry<HostOp> {
    owner: PackId,
    vm: ScriptVm<HostOp>,
}

/// Deterministic cooperative scheduler managing multiple [`ScriptVm`]
/// coroutines in strict [`CoroutineId`] order.
#[derive(Debug)]
pub struct ScriptScheduler<HostOp> {
    limits: SchedulerLimits,
    next_id: u64,
    active: BTreeMap<CoroutineId, Entry<HostOp>>,
}

impl<HostOp> ScriptScheduler<HostOp> {
    /// Creates an empty scheduler enforcing `limits`.
    #[must_use]
    pub fn new(limits: SchedulerLimits) -> Self {
        Self {
            limits,
            next_id: 1,
            active: BTreeMap::new(),
        }
    }

    /// Number of currently live coroutines.
    #[must_use]
    pub fn active_count(&self) -> usize {
        self.active.len()
    }

    /// Validates and spawns a new coroutine owned by `owner`.
    ///
    /// # Errors
    ///
    /// [`SchedulerError`] if at capacity or `program` fails validation.
    pub fn spawn(
        &mut self,
        owner: PackId,
        program: Arc<ScriptProgram<HostOp>>,
    ) -> Result<CoroutineId, SchedulerError> {
        if self.active.len() >= self.limits.max_coroutines {
            return Err(SchedulerError::TooManyCoroutines {
                limit: self.limits.max_coroutines,
            });
        }
        let Some(next) = self.next_id.checked_add(1) else {
            return Err(SchedulerError::IdSpaceExhausted);
        };
        let vm = ScriptVm::new(program, &self.limits.program).map_err(SchedulerError::Script)?;
        let id = CoroutineId(self.next_id);
        self.next_id = next;
        self.active.insert(id, Entry { owner, vm });
        Ok(id)
    }

    /// Cancels and removes coroutine `id`, returning `true` if it existed.
    pub fn cancel(&mut self, id: CoroutineId) -> bool {
        self.active.remove(&id).is_some()
    }

    /// Wakes a specific coroutine waiting on a host `token`.
    ///
    /// # Errors
    ///
    /// [`SchedulerError::UnknownCoroutine`] or [`SchedulerError::Script`].
    pub fn resume_host(
        &mut self,
        id: CoroutineId,
        token: u64,
        value: ScriptVal,
        budget: ScriptBudget,
    ) -> Result<(), SchedulerError> {
        let entry = self
            .active
            .get_mut(&id)
            .ok_or(SchedulerError::UnknownCoroutine(id))?;
        entry
            .vm
            .resume_host(token, value, budget)
            .map_err(SchedulerError::Script)
    }

    /// Delivers `signal` with `value` to every active coroutine currently
    /// waiting on `signal` (in ascending [`CoroutineId`] order), returning the
    /// IDs woken.
    ///
    /// # Errors
    ///
    /// Returns the first [`ScriptError`] if `value` violates `budget` (such as
    /// `StringTooLong` or `StackOverflow`).
    pub fn deliver_signal(
        &mut self,
        signal: &str,
        value: &ScriptVal,
        budget: ScriptBudget,
    ) -> Result<Vec<CoroutineId>, (CoroutineId, ScriptError)> {
        let mut woken = Vec::new();
        for (&id, entry) in &mut self.active {
            if matches!(entry.vm.state(), VmState::Waiting(WaitReason::Signal(s)) if s == signal) {
                entry
                    .vm
                    .resume_signal(signal, value.clone(), budget)
                    .map_err(|err| (id, err))?;
                woken.push(id);
            }
        }
        Ok(woken)
    }

    /// Steps every active coroutine once in ascending [`CoroutineId`] order
    /// under a shared [`SchedulerBudget`], reaping completed and faulted
    /// coroutines cleanly.
    pub fn tick_all(
        &mut self,
        host: &mut dyn ScriptHost<HostOp>,
        budget: SchedulerBudget,
    ) -> TickReport {
        let mut report = TickReport::default();
        let ids: Vec<CoroutineId> = self.active.keys().copied().collect();
        let mut total_steps = 0u32;

        for id in ids {
            let remaining_shared = budget.max_total_steps_per_tick.saturating_sub(total_steps);
            let coro_budget = ScriptBudget {
                max_steps_per_tick: budget.coroutine.max_steps_per_tick.min(remaining_shared),
                ..budget.coroutine
            };
            let mut coro_steps = 0u32;
            let outcome = {
                let Some(entry) = self.active.get_mut(&id) else {
                    continue;
                };
                entry
                    .vm
                    .step_tick_counted(host, coro_budget, &mut coro_steps)
            };
            total_steps = total_steps.saturating_add(coro_steps);
            match outcome {
                Ok(VmYield::Suspended(_)) => {}
                Ok(VmYield::Completed(val)) => {
                    if let Some(entry) = self.active.remove(&id) {
                        report.completed.push((id, entry.owner, val));
                    }
                }
                Err(err) => {
                    if let Some(entry) = self.active.remove(&id) {
                        report.faulted.push((id, entry.owner, err));
                    }
                }
            }
        }

        report.steps_used = total_steps;
        report
    }
}
