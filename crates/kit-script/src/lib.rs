//! Deterministic, bounded cooperative coroutine VM for mod scripts and scenes.
//!
//! `kit-script` provides the shared execution substrate underneath
//! game-specific script and scene surface syntaxes:
//!
//! - **Typed generic host opcodes (`HostOp`):** games keep their own domain
//!   commands (dialogue, movement, animation, camera, play-calling, party ops)
//!   as a strongly typed enum with explicit step costs.
//! - **Embedded `kit-expr` evaluation:** `Instr::EvalExpr` evaluates compiled
//!   [`kit_expr::Program`] expressions directly against values on the script
//!   stack, sharing the tick's step budget.
//! - **Mount-time static validation:** [`ScriptProgram::validate`] checks
//!   bounds, jump/call targets, local indices, expression arities, string
//!   budgets, and host step costs before a script ever runs.
//! - **Deterministic cooperative scheduling:** [`ScriptScheduler`] ticks
//!   multiple coroutines in monotonic [`CoroutineId`] order under a shared
//!   per-tick step budget with frame waits, named signals, host-token waits,
//!   and per-coroutine fault isolation.

#![forbid(unsafe_code)]
#![warn(missing_docs)]

pub mod ir;
pub mod scheduler;
pub mod val;
pub mod vm;

pub use ir::{Instr, ScriptLimits, ScriptProgram, ScriptValidateError, YieldKind};
pub use scheduler::{
    CoroutineId, SchedulerBudget, SchedulerError, SchedulerLimits, ScriptScheduler, TickReport,
};
pub use val::ScriptVal;
pub use vm::{
    HostStep, ScriptBudget, ScriptError, ScriptHost, ScriptVm, VmState, VmYield, WaitReason,
};
