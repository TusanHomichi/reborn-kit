//! Deterministic cooperative coroutine VM executing a validated
//! [`ScriptProgram`].

use crate::ir::{Instr, ScriptLimits, ScriptProgram, ScriptValidateError, YieldKind};
use crate::scheduler::CoroutineId;
use crate::val::ScriptVal;
use kit_expr::{EvalBudget, EvalError, ExprRunner, ExprStep, HostEnv, NoHost};
use kit_pack::manifest::PackId;
use std::fmt;
use std::sync::Arc;

/// Authoritative identity of the currently executing coroutine passed into
/// every [`ScriptHost`] callback so authorization and capability checks cannot
/// be spoofed across packs sharing one scheduler.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ExecContext<'a> {
    /// Deterministic coroutine identifier (`CoroutineId(0)` for standalone VMs).
    pub coroutine: CoroutineId,
    /// Authoritative owning pack identifier.
    pub owner: &'a PackId,
    /// Load-order layer index of `owner`.
    pub layer: usize,
}

/// Deterministic resource budget for one [`ScriptVm::step_tick`] call.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ScriptBudget {
    /// Maximum bytecode, expression, and host-call steps permitted for this
    /// coroutine in one tick.
    pub max_steps_per_tick: u32,
    /// Maximum cumulative steps permitted across one or more ticks for a single
    /// `EvalExpr` evaluation when paused by a shared scheduler budget.
    pub max_expr_steps: u32,
    /// Maximum operand stack height permitted.
    pub max_stack: usize,
    /// Maximum nested subroutine calls permitted (`0` forbids all `Call`
    /// instructions; `1` allows one active subroutine call beneath the root
    /// frame).
    pub max_call_depth: usize,
    /// Maximum byte length permitted for any string value pushed or returned.
    pub max_string_bytes: usize,
}

impl Default for ScriptBudget {
    fn default() -> Self {
        Self {
            max_steps_per_tick: 4096,
            max_expr_steps: 4096,
            max_stack: 128,
            max_call_depth: 32,
            max_string_bytes: 4096,
        }
    }
}

/// Outcome returned by a game's [`ScriptHost::exec`] callback.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HostStep {
    /// Opcode completed immediately, pushing `value` onto the operand stack.
    Return(ScriptVal),
    /// Opcode suspended the coroutine until [`ScriptVm::resume_host`] is called
    /// with the matching opaque `token`.
    Yield {
        /// Opaque host wait token.
        token: u64,
    },
}

/// Game-implemented host environment for a [`ScriptVm`].
pub trait ScriptHost<HostOp> {
    /// Executes one game-defined host opcode on behalf of `ctx` with positional
    /// `args` popped from the operand stack.
    ///
    /// # Errors
    ///
    /// Returns a human-readable error message mapped to [`ScriptError::HostError`].
    fn exec(
        &mut self,
        ctx: &ExecContext<'_>,
        op: &HostOp,
        args: &[ScriptVal],
    ) -> Result<HostStep, String>;

    /// Reads a namespaced boolean flag on behalf of `ctx` (default: `false`).
    ///
    /// # Errors
    ///
    /// Returns an error string on invalid key or denied capability.
    fn read_flag(&mut self, _ctx: &ExecContext<'_>, _key: &str) -> Result<bool, String> {
        Ok(false)
    }

    /// Writes a namespaced boolean flag on behalf of `ctx`.
    ///
    /// # Errors
    ///
    /// Returns an error string on invalid key or denied capability.
    fn write_flag(
        &mut self,
        _ctx: &ExecContext<'_>,
        key: &str,
        _value: bool,
    ) -> Result<(), String> {
        Err(format!("host does not support writing flag `{key}`"))
    }

    /// Reads a namespaced integer variable on behalf of `ctx` (default: `0`).
    ///
    /// # Errors
    ///
    /// Returns an error string on invalid key or denied capability.
    fn read_var(&mut self, _ctx: &ExecContext<'_>, _key: &str) -> Result<i64, String> {
        Ok(0)
    }

    /// Writes a namespaced integer variable on behalf of `ctx`.
    ///
    /// # Errors
    ///
    /// Returns an error string on invalid key or denied capability.
    fn write_var(&mut self, _ctx: &ExecContext<'_>, key: &str, _value: i64) -> Result<(), String> {
        Err(format!("host does not support writing var `{key}`"))
    }

    /// Optional [`kit_expr::HostEnv`] used when executing [`Instr::EvalExpr`]
    /// on behalf of `ctx`. Returning `None` evaluates pure expressions with
    /// [`NoHost`].
    fn expr_host_opt(&mut self, _ctx: &ExecContext<'_>) -> Option<&mut dyn HostEnv> {
        None
    }
}

/// Why a coroutine suspended at the end of a tick.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WaitReason {
    /// Waiting `remaining` more ticks (`0` means resumes on the next tick).
    Frames(u32),
    /// Waiting for [`ScriptVm::resume_signal`] matching `signal`.
    Signal(String),
    /// Waiting for [`ScriptVm::resume_host`] matching `token`.
    Host(u64),
}

/// Outcome of one [`ScriptVm::step_tick`] call.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum VmYield {
    /// Coroutine suspended cleanly and will continue on a future tick/signal.
    Suspended(WaitReason),
    /// Coroutine was deferred because a shared scheduler tick budget reached
    /// zero before this coroutine exceeded its own per-coroutine step limit.
    /// The coroutine remains [`VmState::Running`] and resumes on the next tick.
    Deferred,
    /// Coroutine ran to completion with final return value.
    Completed(ScriptVal),
}

/// High-level lifecycle state of a [`ScriptVm`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum VmState {
    /// Ready to execute instructions.
    Running,
    /// Suspended awaiting frames, signal, or host completion.
    Waiting(WaitReason),
    /// Completed cleanly.
    Completed,
    /// Terminated with a runtime error (cannot be resumed).
    Faulted,
}

/// Deterministic runtime error produced by [`ScriptVm`].
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum ScriptError {
    /// Bytecode failed mount-time static validation.
    Validation(Vec<ScriptValidateError>),
    /// Coroutine exhausted its own per-tick step budget without yielding or halting.
    BudgetExhausted {
        /// Configured step limit.
        limit: u32,
    },
    /// Operand stack underflowed within the active call frame.
    StackUnderflow {
        /// Instruction index.
        pc: usize,
    },
    /// Operand stack exceeded `max_stack`.
    StackOverflow {
        /// Instruction index.
        pc: usize,
    },
    /// Subroutine call nesting exceeded `max_call_depth`.
    CallDepthExceeded {
        /// Maximum nested subroutine calls permitted.
        limit: usize,
    },
    /// Instruction expected a different runtime value type.
    TypeMismatch {
        /// Instruction index.
        pc: usize,
        /// Expected type name.
        expected: &'static str,
    },
    /// String exceeded `max_string_bytes`.
    StringTooLong {
        /// Observed byte length.
        len: usize,
        /// Allowed maximum.
        limit: usize,
    },
    /// Embedded `kit-expr` evaluation failed.
    ExprError {
        /// Instruction index.
        pc: usize,
        /// Underlying expression error.
        error: EvalError,
    },
    /// Host callback returned an error.
    HostError {
        /// Instruction index.
        pc: usize,
        /// Error detail.
        message: String,
    },
    /// Attempted to step or resume a coroutine in an incompatible [`VmState`].
    InvalidState {
        /// Action attempted.
        action: &'static str,
    },
}

impl fmt::Display for ScriptError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Validation(errs) => {
                write!(f, "invalid script bytecode ({} error(s))", errs.len())
            }
            Self::BudgetExhausted { limit } => {
                write!(f, "script step budget exhausted ({limit} steps)")
            }
            Self::StackUnderflow { pc } => write!(f, "instruction {pc}: operand stack underflow"),
            Self::StackOverflow { pc } => write!(f, "instruction {pc}: operand stack overflow"),
            Self::CallDepthExceeded { limit } => {
                write!(f, "script call depth exceeded (limit {limit})")
            }
            Self::TypeMismatch { pc, expected } => {
                write!(f, "instruction {pc}: expected `{expected}` value")
            }
            Self::StringTooLong { len, limit } => {
                write!(f, "script string length {len} exceeds limit {limit}")
            }
            Self::ExprError { pc, error } => {
                write!(f, "instruction {pc}: expression error: {error}")
            }
            Self::HostError { pc, message } => {
                write!(f, "instruction {pc}: host error: {message}")
            }
            Self::InvalidState { action } => {
                write!(f, "cannot {action}: coroutine is not in a valid state")
            }
        }
    }
}

impl std::error::Error for ScriptError {}

#[derive(Debug, Clone)]
struct Frame {
    return_pc: usize,
    /// Lowest operand-stack index owned by this frame; instructions inside this
    /// frame cannot read or pop below `stack_base`, and `Return` truncates back
    /// to `stack_base` before pushing the return value.
    stack_base: usize,
    locals: Vec<ScriptVal>,
}

/// Deterministic cooperative coroutine VM instance.
#[derive(Debug)]
pub struct ScriptVm<HostOp> {
    program: Arc<ScriptProgram<HostOp>>,
    exprs: Vec<Arc<kit_expr::Program>>,
    pc: usize,
    frames: Vec<Frame>,
    stack: Vec<ScriptVal>,
    pending_expr: Option<ExprRunner>,
    state: VmState,
}

impl<HostOp> ScriptVm<HostOp> {
    /// Validates `program` against `limits` and creates a ready-to-run VM.
    ///
    /// # Errors
    ///
    /// Returns [`ScriptError::Validation`] if static validation fails.
    pub fn new(
        program: Arc<ScriptProgram<HostOp>>,
        limits: &ScriptLimits,
    ) -> Result<Self, ScriptError> {
        program.validate(limits).map_err(ScriptError::Validation)?;
        let exprs = program.exprs.iter().cloned().map(Arc::new).collect();
        let locals = vec![ScriptVal::Unit; usize::from(program.local_count)];
        Ok(Self {
            program,
            exprs,
            pc: 0,
            frames: vec![Frame {
                return_pc: 0,
                stack_base: 0,
                locals,
            }],
            stack: Vec::with_capacity(16),
            pending_expr: None,
            state: VmState::Running,
        })
    }

    /// Current lifecycle state of this coroutine.
    #[must_use]
    pub fn state(&self) -> &VmState {
        &self.state
    }

    /// Current instruction pointer (useful for diagnostics).
    #[must_use]
    pub const fn pc(&self) -> usize {
        self.pc
    }

    /// Wakes a coroutine currently suspended in [`WaitReason::Signal`], pushing
    /// `value` onto its operand stack so the next [`Self::step_tick`] resumes.
    ///
    /// # Errors
    ///
    /// Returns [`ScriptError::InvalidState`] if the coroutine is not waiting on
    /// `signal`, or [`ScriptError::StringTooLong`] / [`ScriptError::StackOverflow`]
    /// if `value` violates `budget` (transitioning the VM to [`VmState::Faulted`]
    /// on stack overflow).
    pub fn resume_signal(
        &mut self,
        signal: &str,
        value: ScriptVal,
        budget: ScriptBudget,
    ) -> Result<(), ScriptError> {
        if !matches!(&self.state, VmState::Waiting(WaitReason::Signal(s)) if s == signal) {
            return Err(ScriptError::InvalidState {
                action: "resume signal",
            });
        }
        self.check_and_push_resume(value, budget)
    }

    /// Wakes a coroutine currently suspended in [`WaitReason::Host`], pushing
    /// `value` onto its operand stack so the next [`Self::step_tick`] resumes.
    ///
    /// # Errors
    ///
    /// Returns [`ScriptError::InvalidState`] if the coroutine is not waiting on
    /// `token`, or [`ScriptError::StringTooLong`] / [`ScriptError::StackOverflow`]
    /// if `value` violates `budget` (transitioning the VM to [`VmState::Faulted`]
    /// on stack overflow).
    pub fn resume_host(
        &mut self,
        token: u64,
        value: ScriptVal,
        budget: ScriptBudget,
    ) -> Result<(), ScriptError> {
        if !matches!(self.state, VmState::Waiting(WaitReason::Host(t)) if t == token) {
            return Err(ScriptError::InvalidState {
                action: "resume host wait",
            });
        }
        self.check_and_push_resume(value, budget)
    }

    fn check_and_push_resume(
        &mut self,
        value: ScriptVal,
        budget: ScriptBudget,
    ) -> Result<(), ScriptError> {
        if value.string_len() > budget.max_string_bytes {
            return Err(ScriptError::StringTooLong {
                len: value.string_len(),
                limit: budget.max_string_bytes,
            });
        }
        if self.stack.len() >= budget.max_stack {
            self.state = VmState::Faulted;
            return Err(ScriptError::StackOverflow { pc: self.pc });
        }
        self.stack.push(value);
        self.state = VmState::Running;
        Ok(())
    }

    /// Advances this coroutine for one simulation tick under `budget` and
    /// authoritative execution identity `ctx`.
    ///
    /// # Errors
    ///
    /// Returns [`ScriptError`] and transitions the VM to [`VmState::Faulted`]
    /// on runtime errors (except calling `step_tick` on an already-completed or
    /// faulted coroutine, which returns [`ScriptError::InvalidState`]).
    pub fn step_tick(
        &mut self,
        ctx: &ExecContext<'_>,
        host: &mut dyn ScriptHost<HostOp>,
        budget: ScriptBudget,
    ) -> Result<VmYield, ScriptError> {
        let mut steps = 0u32;
        self.step_tick_bounded(ctx, host, budget, budget.max_steps_per_tick, &mut steps)
    }

    /// Advances this coroutine with both an individual `budget.max_steps_per_tick`
    /// limit (violation faults the coroutine) and a `shared_remaining` limit
    /// (reaching it defers the coroutine cleanly without faulting).
    pub(crate) fn step_tick_bounded(
        &mut self,
        ctx: &ExecContext<'_>,
        host: &mut dyn ScriptHost<HostOp>,
        budget: ScriptBudget,
        shared_remaining: u32,
        steps: &mut u32,
    ) -> Result<VmYield, ScriptError> {
        match &self.state {
            VmState::Completed | VmState::Faulted => {
                return Err(ScriptError::InvalidState {
                    action: "step completed or faulted coroutine",
                });
            }
            VmState::Waiting(WaitReason::Frames(rem)) => {
                if *rem > 0 {
                    let next = *rem - 1;
                    self.state = VmState::Waiting(WaitReason::Frames(next));
                    return Ok(VmYield::Suspended(WaitReason::Frames(next)));
                }
                self.state = VmState::Running;
            }
            VmState::Waiting(reason @ (WaitReason::Signal(_) | WaitReason::Host(_))) => {
                return Ok(VmYield::Suspended(reason.clone()));
            }
            VmState::Running => {}
        }

        match self.run_loop(ctx, host, budget, shared_remaining, steps) {
            Ok(outcome) => Ok(outcome),
            Err(err) => {
                self.state = VmState::Faulted;
                Err(err)
            }
        }
    }

    /// Attempts to charge `cost` against `budget.max_steps_per_tick` and
    /// `shared_remaining`.
    /// - Returns `Ok(true)` if charged cleanly.
    /// - Returns `Ok(false)` if `cost` fits within `per_coro_limit` but exceeds
    ///   `shared_remaining` (caller should defer without advancing `pc`).
    /// - Returns `Err(BudgetExhausted)` if `cost` exceeds `per_coro_limit`.
    fn try_charge(
        steps: &mut u32,
        cost: u32,
        per_coro_limit: u32,
        shared_remaining: u32,
    ) -> Result<bool, ScriptError> {
        let Some(next) = steps.checked_add(cost) else {
            return Err(ScriptError::BudgetExhausted {
                limit: per_coro_limit,
            });
        };
        if next > per_coro_limit {
            return Err(ScriptError::BudgetExhausted {
                limit: per_coro_limit,
            });
        }
        if next > shared_remaining {
            return Ok(false);
        }
        *steps = next;
        Ok(true)
    }

    fn stack_base(&self) -> usize {
        self.frames.last().map_or(0, |f| f.stack_base)
    }

    fn frame_stack_len(&self) -> usize {
        self.stack.len().saturating_sub(self.stack_base())
    }

    fn push(&mut self, val: ScriptVal, budget: ScriptBudget) -> Result<(), ScriptError> {
        if val.string_len() > budget.max_string_bytes {
            return Err(ScriptError::StringTooLong {
                len: val.string_len(),
                limit: budget.max_string_bytes,
            });
        }
        if self.stack.len() >= budget.max_stack {
            return Err(ScriptError::StackOverflow { pc: self.pc });
        }
        self.stack.push(val);
        Ok(())
    }

    fn pop(&mut self) -> Result<ScriptVal, ScriptError> {
        if self.frame_stack_len() == 0 {
            return Err(ScriptError::StackUnderflow { pc: self.pc });
        }
        Ok(self.stack.pop().expect("frame_stack_len > 0"))
    }

    fn step_pending_expr(
        &mut self,
        ctx: &ExecContext<'_>,
        host: &mut dyn ScriptHost<HostOp>,
        budget: ScriptBudget,
        shared_remaining: u32,
        steps: &mut u32,
    ) -> Result<Option<VmYield>, ScriptError> {
        let Some(mut runner) = self.pending_expr.take() else {
            return Ok(None);
        };
        // Recheck result-stack capacity BEFORE resuming so tightening
        // `budget.max_stack` between ticks faults cleanly without running
        // stateful expression host calls.
        if self.stack.len() >= budget.max_stack {
            return Err(ScriptError::StackOverflow { pc: self.pc });
        }
        let per_tick_rem = budget.max_steps_per_tick.saturating_sub(*steps);
        let shared_rem = shared_remaining.saturating_sub(*steps);
        let expr_budget = EvalBudget {
            max_steps: budget.max_expr_steps,
            max_stack: budget.max_stack,
            max_string_bytes: budget.max_string_bytes,
        };
        let mut fallback = NoHost;
        let expr_host: &mut dyn HostEnv = host.expr_host_opt(ctx).unwrap_or(&mut fallback);
        match runner.step(expr_host, expr_budget, per_tick_rem, shared_rem) {
            ExprStep::Done(val, used) => {
                *steps = steps.saturating_add(used);
                self.push(ScriptVal::from_expr_val(val), budget)?;
                self.pc += 1;
                Ok(None)
            }
            ExprStep::Deferred(used) => {
                *steps = steps.saturating_add(used);
                self.pending_expr = Some(runner);
                Ok(Some(VmYield::Deferred))
            }
            ExprStep::Err(error, used) => {
                *steps = steps.saturating_add(used);
                Err(ScriptError::ExprError { pc: self.pc, error })
            }
        }
    }

    fn run_loop(
        &mut self,
        ctx: &ExecContext<'_>,
        host: &mut dyn ScriptHost<HostOp>,
        budget: ScriptBudget,
        shared_remaining: u32,
        steps: &mut u32,
    ) -> Result<VmYield, ScriptError> {
        let program = Arc::clone(&self.program);
        loop {
            if let Some(yielded) =
                self.step_pending_expr(ctx, host, budget, shared_remaining, steps)?
            {
                return Ok(yielded);
            }
            if self.pc >= program.code.len() {
                self.state = VmState::Completed;
                return Ok(VmYield::Completed(ScriptVal::Unit));
            }
            let instr = &program.code[self.pc];
            let base_cost = match instr {
                Instr::HostCall { step_cost, .. } => *step_cost,
                _ => 1,
            };
            if !Self::try_charge(
                steps,
                base_cost,
                budget.max_steps_per_tick,
                shared_remaining,
            )? {
                return Ok(VmYield::Deferred);
            }

            match instr {
                Instr::Nop => {
                    self.pc += 1;
                }
                Instr::Push(val) => {
                    self.push(val.clone(), budget)?;
                    self.pc += 1;
                }
                Instr::Pop => {
                    let _ = self.pop()?;
                    self.pc += 1;
                }
                Instr::Dup => {
                    if self.frame_stack_len() == 0 {
                        return Err(ScriptError::StackUnderflow { pc: self.pc });
                    }
                    let top = self.stack.last().cloned().expect("frame_stack_len > 0");
                    self.push(top, budget)?;
                    self.pc += 1;
                }
                Instr::LoadLocal(slot) => {
                    let val = self.frames.last().expect("active frame").locals[usize::from(*slot)]
                        .clone();
                    self.push(val, budget)?;
                    self.pc += 1;
                }
                Instr::StoreLocal(slot) => {
                    let val = self.pop()?;
                    self.frames.last_mut().expect("active frame").locals[usize::from(*slot)] = val;
                    self.pc += 1;
                }
                Instr::Jump(target) => {
                    self.pc = *target as usize;
                }
                Instr::JumpIfFalse(target) => {
                    let cond = self.pop()?.as_bool().ok_or(ScriptError::TypeMismatch {
                        pc: self.pc,
                        expected: "bool",
                    })?;
                    if !cond {
                        self.pc = *target as usize;
                    } else {
                        self.pc += 1;
                    }
                }
                Instr::JumpIfTrue(target) => {
                    let cond = self.pop()?.as_bool().ok_or(ScriptError::TypeMismatch {
                        pc: self.pc,
                        expected: "bool",
                    })?;
                    if cond {
                        self.pc = *target as usize;
                    } else {
                        self.pc += 1;
                    }
                }
                Instr::Call { target, arity } => {
                    // `frames.len() - 1` is the number of active subroutine calls
                    // beneath the root frame.
                    if self.frames.len().saturating_sub(1) >= budget.max_call_depth {
                        return Err(ScriptError::CallDepthExceeded {
                            limit: budget.max_call_depth,
                        });
                    }
                    let arity_usize = usize::from(*arity);
                    if self.frame_stack_len() < arity_usize {
                        return Err(ScriptError::StackUnderflow { pc: self.pc });
                    }
                    let start = self.stack.len() - arity_usize;
                    let mut locals = vec![ScriptVal::Unit; usize::from(program.local_count)];
                    for (idx, arg) in self.stack.drain(start..).enumerate() {
                        locals[idx] = arg;
                    }
                    let callee_base = self.stack.len();
                    self.frames.push(Frame {
                        return_pc: self.pc + 1,
                        stack_base: callee_base,
                        locals,
                    });
                    self.pc = *target as usize;
                }
                Instr::Return => {
                    let ret_val = self.pop()?;
                    let frame = self.frames.pop().expect("active frame");
                    // Drop any unconsumed temporaries left by the returning frame.
                    self.stack.truncate(frame.stack_base);
                    if self.frames.is_empty() {
                        if ret_val.string_len() > budget.max_string_bytes {
                            return Err(ScriptError::StringTooLong {
                                len: ret_val.string_len(),
                                limit: budget.max_string_bytes,
                            });
                        }
                        self.state = VmState::Completed;
                        return Ok(VmYield::Completed(ret_val));
                    }
                    self.push(ret_val, budget)?;
                    self.pc = frame.return_pc;
                }
                Instr::EvalExpr {
                    expr_index,
                    arg_count,
                } => {
                    let argc = usize::from(*arg_count);
                    if self.frame_stack_len() < argc {
                        return Err(ScriptError::StackUnderflow { pc: self.pc });
                    }
                    let start = self.stack.len() - argc;
                    if start >= budget.max_stack {
                        return Err(ScriptError::StackOverflow { pc: self.pc });
                    }
                    let mut expr_args = Vec::with_capacity(argc);
                    for val in self.stack.drain(start..) {
                        let ev = val.to_expr_val().ok_or(ScriptError::TypeMismatch {
                            pc: self.pc,
                            expected: "int, bool, or str",
                        })?;
                        expr_args.push(ev);
                    }
                    let idx = *expr_index as usize;
                    let expr_budget = EvalBudget {
                        max_steps: budget.max_expr_steps,
                        max_stack: budget.max_stack,
                        max_string_bytes: budget.max_string_bytes,
                    };
                    let runner =
                        ExprRunner::new(Arc::clone(&self.exprs[idx]), &expr_args, expr_budget)
                            .map_err(|error| ScriptError::ExprError { pc: self.pc, error })?;
                    self.pending_expr = Some(runner);
                    if let Some(yielded) =
                        self.step_pending_expr(ctx, host, budget, shared_remaining, steps)?
                    {
                        return Ok(yielded);
                    }
                }
                Instr::ReadFlag(key) => {
                    if self.stack.len() >= budget.max_stack {
                        return Err(ScriptError::StackOverflow { pc: self.pc });
                    }
                    let val =
                        host.read_flag(ctx, key)
                            .map_err(|message| ScriptError::HostError {
                                pc: self.pc,
                                message,
                            })?;
                    self.push(ScriptVal::Bool(val), budget)?;
                    self.pc += 1;
                }
                Instr::WriteFlag(key) => {
                    let val = self.pop()?.as_bool().ok_or(ScriptError::TypeMismatch {
                        pc: self.pc,
                        expected: "bool",
                    })?;
                    host.write_flag(ctx, key, val)
                        .map_err(|message| ScriptError::HostError {
                            pc: self.pc,
                            message,
                        })?;
                    self.pc += 1;
                }
                Instr::ReadVar(key) => {
                    if self.stack.len() >= budget.max_stack {
                        return Err(ScriptError::StackOverflow { pc: self.pc });
                    }
                    let val =
                        host.read_var(ctx, key)
                            .map_err(|message| ScriptError::HostError {
                                pc: self.pc,
                                message,
                            })?;
                    self.push(ScriptVal::Int(val), budget)?;
                    self.pc += 1;
                }
                Instr::WriteVar(key) => {
                    let val = self.pop()?.as_int().ok_or(ScriptError::TypeMismatch {
                        pc: self.pc,
                        expected: "int",
                    })?;
                    host.write_var(ctx, key, val)
                        .map_err(|message| ScriptError::HostError {
                            pc: self.pc,
                            message,
                        })?;
                    self.pc += 1;
                }
                Instr::Yield(kind) => {
                    self.pc += 1;
                    let reason = match kind {
                        YieldKind::WaitFrames(frames) => {
                            WaitReason::Frames(frames.saturating_sub(1))
                        }
                        YieldKind::WaitSignal(sig) => WaitReason::Signal(sig.clone()),
                    };
                    self.state = VmState::Waiting(reason.clone());
                    return Ok(VmYield::Suspended(reason));
                }
                Instr::HostCall { op, arity, .. } => {
                    let argc = usize::from(*arity);
                    if self.frame_stack_len() < argc {
                        return Err(ScriptError::StackUnderflow { pc: self.pc });
                    }
                    let start = self.stack.len() - argc;
                    // Check post-call stack capacity BEFORE invoking host.
                    if start >= budget.max_stack {
                        return Err(ScriptError::StackOverflow { pc: self.pc });
                    }
                    let args: Vec<ScriptVal> = self.stack.drain(start..).collect();
                    let step =
                        host.exec(ctx, op, &args)
                            .map_err(|message| ScriptError::HostError {
                                pc: self.pc,
                                message,
                            })?;
                    self.pc += 1;
                    match step {
                        HostStep::Return(val) => {
                            self.push(val, budget)?;
                        }
                        HostStep::Yield { token } => {
                            let reason = WaitReason::Host(token);
                            self.state = VmState::Waiting(reason.clone());
                            return Ok(VmYield::Suspended(reason));
                        }
                    }
                }
                Instr::Halt => {
                    self.state = VmState::Completed;
                    return Ok(VmYield::Completed(ScriptVal::Unit));
                }
            }
        }
    }
}
