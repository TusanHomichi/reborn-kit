//! Deterministic, bounded cooperative coroutine VM for mod scripts and scenes.
//!
//! `kit-script` provides the shared execution substrate underneath
//! game-specific script and scene surface syntaxes:
//!
//! - **Typed generic host opcodes (`HostOp`):** games keep their own domain
//!   commands (dialogue, movement, animation, camera, play-calling, party ops)
//!   as a strongly typed enum with explicit step costs.
//! - **Authoritative execution context ([`ExecContext`]):** every [`ScriptHost`]
//!   callback receives the scheduler-owned `(coroutine, owner, layer)` so
//!   mixed-owner schedulers can never spoof pack capabilities or state
//!   namespaces.
//! - **Embedded `kit-expr` evaluation:** `Instr::EvalExpr` evaluates compiled
//!   [`kit_expr::Program`] expressions directly against values on the script
//!   stack, charging exact steps on both success and failure.
//! - **Mount-time static validation:** [`ScriptProgram::validate`] checks
//!   bounds, jump/call targets, local indices, expression arities, aggregate
//!   expression/string/table storage limits, and host step costs before a
//!   script ever runs.
//! - **Deterministic cooperative scheduling:** [`ScriptScheduler`] ticks
//!   multiple coroutines in monotonic [`CoroutineId`] order under a shared
//!   per-tick step budget with non-destructive shared-budget deferral, frame
//!   waits, named signals, host-token waits, and per-coroutine fault isolation.

#![forbid(unsafe_code)]
#![warn(missing_docs)]

pub mod ir;
pub mod scheduler;
pub mod val;
pub mod vm;

pub use ir::{Instr, ScriptLimits, ScriptProgram, ScriptValidateError, YieldKind};
pub use scheduler::{
    CoroutineId, SchedulerBudget, SchedulerError, SchedulerLimits, ScriptScheduler, SignalReport,
    TickReport,
};
pub use val::ScriptVal;
pub use vm::{
    ExecContext, HostStep, ScriptBudget, ScriptError, ScriptHost, ScriptVm, VmState, VmYield,
    WaitReason,
};
