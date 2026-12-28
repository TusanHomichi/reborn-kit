//! Bytecode IR and mount-time static validator for `kit-script`.

use crate::val::ScriptVal;
use kit_expr::Program as ExprProgram;
use std::fmt;

/// Cooperative suspension directive executed by [`Instr::Yield`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum YieldKind {
    /// Pause execution across tick boundaries:
    /// - `WaitFrames(0)` and `WaitFrames(1)` both end the current tick and
    ///   resume on the very next tick (`WaitReason::Frames(0)`).
    /// - `WaitFrames(n)` for `n >= 2` skips `n - 1` full ticks before resuming
    ///   on the `n`-th subsequent tick.
    WaitFrames(u32),
    /// Pause until the host resumes this coroutine on `signal` with a [`ScriptVal`].
    WaitSignal(String),
}

/// One bytecode instruction inside a [`ScriptProgram`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Instr<HostOp> {
    /// No-op.
    Nop,
    /// Push constant value onto the operand stack.
    Push(ScriptVal),
    /// Discard top-of-stack value.
    Pop,
    /// Duplicate top-of-stack value.
    Dup,
    /// Push current frame's local slot `idx`.
    LoadLocal(u16),
    /// Pop top-of-stack into current frame's local slot `idx`.
    StoreLocal(u16),
    /// Unconditional jump to instruction index `target`.
    Jump(u32),
    /// Pop boolean; jump to `target` if `false`.
    JumpIfFalse(u32),
    /// Pop boolean; jump to `target` if `true`.
    JumpIfTrue(u32),
    /// Call subroutine at instruction index `target`, popping `arity` arguments
    /// into callee local slots `0..arity`.
    Call {
        /// First instruction of callee.
        target: u32,
        /// Number of stack arguments passed into callee locals `0..arity`.
        arity: u16,
    },
    /// Return top-of-stack value to caller (or complete the coroutine at top level).
    Return,
    /// Pop `arg_count` values and evaluate compiled `kit-expr` `exprs[expr_index]`,
    /// pushing the expression's result.
    EvalExpr {
        /// Index into [`ScriptProgram::exprs`].
        expr_index: u32,
        /// Expected parameter count (validated against `exprs[expr_index]`).
        arg_count: u16,
    },
    /// Read a namespaced boolean flag through [`crate::ScriptHost::read_flag`]
    /// and push `ScriptVal::Bool`.
    ReadFlag(String),
    /// Pop `ScriptVal::Bool` and write through [`crate::ScriptHost::write_flag`].
    WriteFlag(String),
    /// Read a namespaced integer var through [`crate::ScriptHost::read_var`]
    /// and push `ScriptVal::Int`.
    ReadVar(String),
    /// Pop `ScriptVal::Int` and write through [`crate::ScriptHost::write_var`].
    WriteVar(String),
    /// Suspend the coroutine cooperatively.
    Yield(YieldKind),
    /// Invoke a game-defined host opcode with explicit step cost (`> 0`).
    HostCall {
        /// Game-specific opcode payload.
        op: HostOp,
        /// Number of stack arguments popped and passed to [`crate::ScriptHost::exec`].
        arity: u16,
        /// Explicit step cost charged against [`crate::ScriptBudget::max_steps_per_tick`].
        step_cost: u32,
    },
    /// Complete the coroutine immediately with `ScriptVal::Unit`.
    Halt,
}

/// Mount-time static safety limits checked by [`ScriptProgram::validate`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ScriptLimits {
    /// Maximum instructions in one program.
    pub max_instructions: usize,
    /// Maximum local variable slots per call frame.
    pub max_locals: u16,
    /// Maximum embedded `kit-expr` programs.
    pub max_exprs: usize,
    /// Maximum aggregate bytecode instructions across all embedded expressions.
    pub max_total_expr_instructions: usize,
    /// Maximum aggregate lookup-table points across all embedded expressions.
    pub max_total_expr_table_points: usize,
    /// Maximum byte length of any single string constant or key (including
    /// literals inside embedded expressions).
    pub max_string_bytes: usize,
    /// Maximum aggregate string bytes across the program and all embedded
    /// expressions.
    pub max_total_string_bytes: usize,
}

impl Default for ScriptLimits {
    fn default() -> Self {
        Self {
            max_instructions: 4096,
            max_locals: 64,
            max_exprs: 256,
            max_total_expr_instructions: 16_384,
            max_total_expr_table_points: 2_048,
            max_string_bytes: 4096,
            max_total_string_bytes: 64 * 1024,
        }
    }
}

/// Static validation failure for a [`ScriptProgram`].
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum ScriptValidateError {
    /// Program contains zero instructions.
    EmptyProgram,
    /// Program exceeded a configured [`ScriptLimits`] bound.
    LimitExceeded {
        /// Which bound was exceeded.
        limit: &'static str,
        /// Observed count.
        found: usize,
        /// Allowed maximum.
        max: usize,
    },
    /// Jump or call target points past the end of `code`.
    InvalidJumpTarget {
        /// Instruction index containing the jump/call.
        pc: usize,
        /// Out-of-bounds target index.
        target: u32,
    },
    /// Local slot access or call arity exceeds `local_count`.
    LocalOutOfBounds {
        /// Instruction index.
        pc: usize,
        /// Referenced local index or arity.
        slot: u16,
        /// Program's declared `local_count`.
        local_count: u16,
    },
    /// `EvalExpr` references a missing `expr_index` or mismatched `arg_count`.
    InvalidExprRef {
        /// Instruction index.
        pc: usize,
        /// Referenced expression index.
        expr_index: u32,
        /// Detail explaining the mismatch.
        reason: String,
    },
    /// `HostCall` declared `step_cost == 0`.
    ZeroHostStepCost {
        /// Instruction index.
        pc: usize,
    },
}

impl fmt::Display for ScriptValidateError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::EmptyProgram => f.write_str("script program cannot be empty"),
            Self::LimitExceeded { limit, found, max } => {
                write!(f, "script {limit} exceeded ({found} > {max})")
            }
            Self::InvalidJumpTarget { pc, target } => {
                write!(
                    f,
                    "instruction {pc}: jump/call target {target} is out of bounds"
                )
            }
            Self::LocalOutOfBounds {
                pc,
                slot,
                local_count,
            } => write!(
                f,
                "instruction {pc}: local slot {slot} exceeds declared local_count {local_count}"
            ),
            Self::InvalidExprRef {
                pc,
                expr_index,
                reason,
            } => write!(f, "instruction {pc}: invalid expr #{expr_index}: {reason}"),
            Self::ZeroHostStepCost { pc } => {
                write!(f, "instruction {pc}: host call must have step_cost > 0")
            }
        }
    }
}

impl std::error::Error for ScriptValidateError {}

/// Validated bytecode program executed by [`crate::ScriptVm`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ScriptProgram<HostOp> {
    /// Number of local variable slots per frame.
    pub local_count: u16,
    /// Embedded compiled `kit-expr` programs referenced by [`Instr::EvalExpr`].
    pub exprs: Vec<ExprProgram>,
    /// Linear instruction stream.
    pub code: Vec<Instr<HostOp>>,
}

impl<HostOp> ScriptProgram<HostOp> {
    /// Constructs a new program (call [`Self::validate`] before running).
    #[must_use]
    pub fn new(local_count: u16, exprs: Vec<ExprProgram>, code: Vec<Instr<HostOp>>) -> Self {
        Self {
            local_count,
            exprs,
            code,
        }
    }

    /// Validates all static invariants of this program against `limits`,
    /// collecting every error found.
    ///
    /// # Errors
    ///
    /// Returns every [`ScriptValidateError`] detected.
    pub fn validate(&self, limits: &ScriptLimits) -> Result<(), Vec<ScriptValidateError>> {
        let mut errors = Vec::new();
        if self.code.is_empty() {
            errors.push(ScriptValidateError::EmptyProgram);
            return Err(errors);
        }
        if self.code.len() > limits.max_instructions {
            errors.push(ScriptValidateError::LimitExceeded {
                limit: "instruction count",
                found: self.code.len(),
                max: limits.max_instructions,
            });
            return Err(errors);
        }
        if self.local_count > limits.max_locals {
            errors.push(ScriptValidateError::LimitExceeded {
                limit: "local slot count",
                found: usize::from(self.local_count),
                max: usize::from(limits.max_locals),
            });
        }
        if self.exprs.len() > limits.max_exprs {
            errors.push(ScriptValidateError::LimitExceeded {
                limit: "embedded expression count",
                found: self.exprs.len(),
                max: limits.max_exprs,
            });
        }

        let mut total_str_bytes = 0usize;
        let mut total_expr_instrs = 0usize;
        let mut total_expr_table_pts = 0usize;
        for expr in &self.exprs {
            let max_lit = expr.max_string_bytes();
            if max_lit > limits.max_string_bytes {
                errors.push(ScriptValidateError::LimitExceeded {
                    limit: "embedded expression string byte length",
                    found: max_lit,
                    max: limits.max_string_bytes,
                });
            }
            total_str_bytes = total_str_bytes.saturating_add(expr.string_bytes());
            total_expr_instrs = total_expr_instrs.saturating_add(expr.instruction_count());
            total_expr_table_pts = total_expr_table_pts.saturating_add(expr.table_point_count());
        }
        if total_expr_instrs > limits.max_total_expr_instructions {
            errors.push(ScriptValidateError::LimitExceeded {
                limit: "total embedded expression instruction count",
                found: total_expr_instrs,
                max: limits.max_total_expr_instructions,
            });
        }
        if total_expr_table_pts > limits.max_total_expr_table_points {
            errors.push(ScriptValidateError::LimitExceeded {
                limit: "total embedded expression table points",
                found: total_expr_table_pts,
                max: limits.max_total_expr_table_points,
            });
        }

        let mut check_str = |len: usize, errors: &mut Vec<ScriptValidateError>| {
            if len > limits.max_string_bytes {
                errors.push(ScriptValidateError::LimitExceeded {
                    limit: "string byte length",
                    found: len,
                    max: limits.max_string_bytes,
                });
            }
            total_str_bytes = total_str_bytes.saturating_add(len);
        };

        let code_len = self.code.len();
        for (pc, instr) in self.code.iter().enumerate() {
            match instr {
                Instr::Push(ScriptVal::Str(s)) => check_str(s.len(), &mut errors),
                Instr::ReadFlag(s)
                | Instr::WriteFlag(s)
                | Instr::ReadVar(s)
                | Instr::WriteVar(s)
                | Instr::Yield(YieldKind::WaitSignal(s)) => check_str(s.len(), &mut errors),
                Instr::LoadLocal(slot) | Instr::StoreLocal(slot) => {
                    if *slot >= self.local_count {
                        errors.push(ScriptValidateError::LocalOutOfBounds {
                            pc,
                            slot: *slot,
                            local_count: self.local_count,
                        });
                    }
                }
                Instr::Jump(target) | Instr::JumpIfFalse(target) | Instr::JumpIfTrue(target) => {
                    if (*target as usize) >= code_len {
                        errors.push(ScriptValidateError::InvalidJumpTarget {
                            pc,
                            target: *target,
                        });
                    }
                }
                Instr::Call { target, arity } => {
                    if (*target as usize) >= code_len {
                        errors.push(ScriptValidateError::InvalidJumpTarget {
                            pc,
                            target: *target,
                        });
                    }
                    if *arity > self.local_count {
                        errors.push(ScriptValidateError::LocalOutOfBounds {
                            pc,
                            slot: *arity,
                            local_count: self.local_count,
                        });
                    }
                }
                Instr::EvalExpr {
                    expr_index,
                    arg_count,
                } => {
                    let Some(expr) = self.exprs.get(*expr_index as usize) else {
                        errors.push(ScriptValidateError::InvalidExprRef {
                            pc,
                            expr_index: *expr_index,
                            reason: format!(
                                "index out of bounds (program has {} exprs)",
                                self.exprs.len()
                            ),
                        });
                        continue;
                    };
                    let expected = expr.signature().params.len();
                    if usize::from(*arg_count) != expected {
                        errors.push(ScriptValidateError::InvalidExprRef {
                            pc,
                            expr_index: *expr_index,
                            reason: format!(
                                "expected {expected} argument(s), instruction passes {arg_count}"
                            ),
                        });
                    }
                }
                Instr::HostCall { step_cost, .. } => {
                    if *step_cost == 0 {
                        errors.push(ScriptValidateError::ZeroHostStepCost { pc });
                    }
                }
                Instr::Nop
                | Instr::Push(_)
                | Instr::Pop
                | Instr::Dup
                | Instr::Return
                | Instr::Yield(YieldKind::WaitFrames(_))
                | Instr::Halt => {}
            }
        }

        if total_str_bytes > limits.max_total_string_bytes {
            errors.push(ScriptValidateError::LimitExceeded {
                limit: "total string bytes",
                found: total_str_bytes,
                max: limits.max_total_string_bytes,
            });
        }

        if errors.is_empty() {
            Ok(())
        } else {
            Err(errors)
        }
    }
}
