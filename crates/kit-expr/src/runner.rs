//! Resumable step-bounded evaluator ([`ExprRunner`]) for embedding `kit-expr`
//! inside cooperative schedulers with shared per-tick step budgets.

use crate::ast::{BinaryOp, UnaryOp};
use crate::compiler::{Builtin, Instr, Program};
use crate::error::EvalError;
use crate::ty::Val;
use crate::vm::{EvalBudget, HostEnv, eval_binary, eval_builtin, eval_table, validate_inputs};
use std::sync::Arc;

/// Step outcome of a resumable [`ExprRunner::step`] execution.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ExprStep {
    /// Expression completed with `(value, steps_consumed_this_call)`.
    Done(Val, u32),
    /// Expression paused before exceeding `shared_remaining`, consuming
    /// `steps_consumed_this_call` steps without duplicating completed host
    /// calls or losing operands.
    Deferred(u32),
    /// Expression failed with `(error, steps_consumed_this_call)`.
    Err(EvalError, u32),
}

/// Resumable, deterministic VM execution state bound to one [`Program`].
///
/// Allows embedding schedulers (such as `kit-script`) to pause an expression
/// cleanly when a shared per-tick step budget runs out and resume it on the
/// next tick from the exact instruction without re-executing earlier host calls.
#[derive(Debug, Clone)]
pub struct ExprRunner {
    program: Arc<Program>,
    pc: usize,
    slots: Vec<OwnedVmVal>,
    stack: Vec<OwnedVmVal>,
    total_steps: u32,
    finished: bool,
}

#[derive(Debug, Clone)]
enum OwnedVmVal {
    Int(i64),
    Bool(bool),
    Str(Arc<str>),
}

impl OwnedVmVal {
    fn from_val(val: &Val) -> Self {
        match val {
            Val::Int(n) => Self::Int(*n),
            Val::Bool(b) => Self::Bool(*b),
            Val::Str(s) => Self::Str(Arc::from(s.as_str())),
        }
    }

    fn from_owned_val(val: Val) -> Self {
        match val {
            Val::Int(n) => Self::Int(n),
            Val::Bool(b) => Self::Bool(b),
            Val::Str(s) => Self::Str(Arc::from(s)),
        }
    }

    fn into_val(self) -> Val {
        match self {
            Self::Int(n) => Val::Int(n),
            Self::Bool(b) => Val::Bool(b),
            Self::Str(s) => Val::Str(s.to_string()),
        }
    }

    fn as_int(&self) -> Option<i64> {
        match self {
            Self::Int(n) => Some(*n),
            _ => None,
        }
    }

    fn as_bool(&self) -> Option<bool> {
        match self {
            Self::Bool(b) => Some(*b),
            _ => None,
        }
    }
}

impl ExprRunner {
    /// Validates `inputs` against `program` and `budget` and constructs a
    /// ready-to-step runner bound to `program` at instruction 0.
    ///
    /// # Errors
    ///
    /// [`EvalError`] on input count, type, or string-length violations.
    pub fn new(
        program: Arc<Program>,
        inputs: &[Val],
        budget: EvalBudget,
    ) -> Result<Self, EvalError> {
        validate_inputs(&program.signature.params, inputs, budget)?;
        let mut slots = Vec::with_capacity(program.slot_count);
        slots.extend(inputs.iter().map(OwnedVmVal::from_val));
        slots.resize(program.slot_count, OwnedVmVal::Int(0));
        Ok(Self {
            program,
            pc: 0,
            slots,
            stack: Vec::with_capacity(16),
            total_steps: 0,
            finished: false,
        })
    }

    /// Advances execution until completion, error, cumulative expression
    /// `budget.max_steps` exhaustion, `per_tick_limit` exhaustion, or
    /// `shared_remaining` deferral.
    ///
    /// Stepping a runner after it has already returned [`ExprStep::Done`] or
    /// [`ExprStep::Err`] returns [`EvalError::AlreadyFinished`] with 0 steps.
    pub fn step(
        &mut self,
        host: &mut dyn HostEnv,
        budget: EvalBudget,
        per_tick_limit: u32,
        shared_remaining: u32,
    ) -> ExprStep {
        if self.finished {
            return ExprStep::Err(EvalError::AlreadyFinished, 0);
        }
        let program = Arc::clone(&self.program);
        let mut used = 0u32;

        while self.pc < program.code.len() {
            // Compute the total step cost of the upcoming instruction BEFORE
            // popping operands or invoking any host callback so a shared-budget
            // deferral leaves state untouched.
            let instr_cost = match &program.code[self.pc] {
                Instr::CallHost { step_cost, .. } => Some((*step_cost).max(1)),
                Instr::Binary(BinaryOp::Eq | BinaryOp::Ne) => {
                    let len = self.stack.len();
                    if len >= 2
                        && let (OwnedVmVal::Str(a), OwnedVmVal::Str(b)) =
                            (&self.stack[len - 2], &self.stack[len - 1])
                    {
                        u32::try_from(a.len().min(b.len()) / 64)
                            .ok()
                            .and_then(|extra| 1u32.checked_add(extra))
                    } else {
                        Some(1)
                    }
                }
                _ => Some(1),
            };

            let Some(instr_cost) = instr_cost else {
                self.finished = true;
                return ExprStep::Err(
                    EvalError::BudgetExhausted {
                        limit: budget.max_steps,
                    },
                    used,
                );
            };
            let next_total = self.total_steps.checked_add(instr_cost);
            if next_total.is_none_or(|n| n > budget.max_steps) {
                self.finished = true;
                return ExprStep::Err(
                    EvalError::BudgetExhausted {
                        limit: budget.max_steps,
                    },
                    used,
                );
            }
            let next_tick = used.checked_add(instr_cost);
            if next_tick.is_none_or(|n| n > per_tick_limit) {
                self.finished = true;
                return ExprStep::Err(
                    EvalError::BudgetExhausted {
                        limit: per_tick_limit,
                    },
                    used,
                );
            }
            if next_tick.is_none_or(|n| n > shared_remaining) {
                return ExprStep::Deferred(used);
            }
            self.total_steps = next_total.expect("checked");
            used = next_tick.expect("checked");

            let push = |stack: &mut Vec<OwnedVmVal>, val: OwnedVmVal| -> Result<(), EvalError> {
                if stack.len() >= budget.max_stack {
                    return Err(EvalError::StackOverflow);
                }
                stack.push(val);
                Ok(())
            };

            let step_res: Result<(), EvalError> = match &program.code[self.pc] {
                Instr::PushInt(n) => {
                    push(&mut self.stack, OwnedVmVal::Int(*n)).map(|()| self.pc += 1)
                }
                Instr::PushBool(b) => {
                    push(&mut self.stack, OwnedVmVal::Bool(*b)).map(|()| self.pc += 1)
                }
                Instr::PushStr(idx) => push(
                    &mut self.stack,
                    OwnedVmVal::Str(Arc::from(program.strings[*idx].as_str())),
                )
                .map(|()| self.pc += 1),
                Instr::LoadSlot(slot) => {
                    push(&mut self.stack, self.slots[*slot].clone()).map(|()| self.pc += 1)
                }
                Instr::StoreSlot(slot) => {
                    let val = self.stack.pop().expect("typechecked stack");
                    self.slots[*slot] = val;
                    self.pc += 1;
                    Ok(())
                }
                Instr::Unary(op) => {
                    let val = self.stack.pop().expect("typechecked stack");
                    match (op, val) {
                        (UnaryOp::Neg, OwnedVmVal::Int(n)) => n
                            .checked_neg()
                            .ok_or(EvalError::IntegerOverflow)
                            .and_then(|v| push(&mut self.stack, OwnedVmVal::Int(v)))
                            .map(|()| self.pc += 1),
                        (UnaryOp::BitNot, OwnedVmVal::Int(n)) => {
                            push(&mut self.stack, OwnedVmVal::Int(!n)).map(|()| self.pc += 1)
                        }
                        (UnaryOp::Not, OwnedVmVal::Bool(b)) => {
                            push(&mut self.stack, OwnedVmVal::Bool(!b)).map(|()| self.pc += 1)
                        }
                        _ => unreachable!("typechecked unary op"),
                    }
                }
                Instr::Binary(op) => {
                    let rhs = self.stack.pop().expect("typechecked stack");
                    let lhs = self.stack.pop().expect("typechecked stack");
                    eval_binary_owned(*op, lhs, rhs)
                        .and_then(|out| push(&mut self.stack, out))
                        .map(|()| self.pc += 1)
                }
                Instr::Builtin(builtin) => eval_builtin_owned(*builtin, &mut self.stack)
                    .and_then(|out| push(&mut self.stack, OwnedVmVal::Int(out)))
                    .map(|()| self.pc += 1),
                Instr::CallHost {
                    index, arity, ret, ..
                } => {
                    let start = self.stack.len() - *arity;
                    if start >= budget.max_stack {
                        Err(EvalError::StackOverflow)
                    } else {
                        let args: Vec<Val> = self
                            .stack
                            .drain(start..)
                            .map(OwnedVmVal::into_val)
                            .collect();
                        match host.call(*index, &args) {
                            Err(message) => Err(EvalError::HostError {
                                name: program
                                    .host_names
                                    .get(*index)
                                    .cloned()
                                    .unwrap_or_else(|| format!("#{index}")),
                                message,
                            }),
                            Ok(res) if res.ty() != *ret => Err(EvalError::HostError {
                                name: program
                                    .host_names
                                    .get(*index)
                                    .cloned()
                                    .unwrap_or_else(|| format!("#{index}")),
                                message: format!(
                                    "expected return type `{ret}`, got `{}`",
                                    res.ty()
                                ),
                            }),
                            Ok(Val::Str(ref s)) if s.len() > budget.max_string_bytes => {
                                Err(EvalError::StringTooLong {
                                    len: s.len(),
                                    limit: budget.max_string_bytes,
                                })
                            }
                            Ok(res) => push(&mut self.stack, OwnedVmVal::from_owned_val(res))
                                .map(|()| self.pc += 1),
                        }
                    }
                }
                Instr::JumpIfFalse(target) => {
                    let cond = self
                        .stack
                        .pop()
                        .and_then(|v| v.as_bool())
                        .expect("typechecked bool");
                    self.pc = if !cond { *target } else { self.pc + 1 };
                    Ok(())
                }
                Instr::JumpIfTrueKeep(target) => {
                    let cond = self
                        .stack
                        .last()
                        .and_then(OwnedVmVal::as_bool)
                        .expect("typechecked bool");
                    if cond {
                        self.pc = *target;
                    } else {
                        self.stack.pop();
                        self.pc += 1;
                    }
                    Ok(())
                }
                Instr::JumpIfFalseKeep(target) => {
                    let cond = self
                        .stack
                        .last()
                        .and_then(OwnedVmVal::as_bool)
                        .expect("typechecked bool");
                    if !cond {
                        self.pc = *target;
                    } else {
                        self.stack.pop();
                        self.pc += 1;
                    }
                    Ok(())
                }
                Instr::Jump(target) => {
                    self.pc = *target;
                    Ok(())
                }
                Instr::TableLookup {
                    table_index,
                    interpolate,
                } => {
                    let x = self
                        .stack
                        .pop()
                        .and_then(|v| v.as_int())
                        .expect("typechecked int");
                    let out = eval_table(&program.tables[*table_index], x, *interpolate);
                    push(&mut self.stack, OwnedVmVal::Int(out)).map(|()| self.pc += 1)
                }
                Instr::AccumAdd => {
                    let rhs = self
                        .stack
                        .pop()
                        .and_then(|v| v.as_int())
                        .expect("typechecked int");
                    let lhs = self
                        .stack
                        .pop()
                        .and_then(|v| v.as_int())
                        .expect("typechecked int");
                    lhs.checked_add(rhs)
                        .ok_or(EvalError::IntegerOverflow)
                        .and_then(|sum| push(&mut self.stack, OwnedVmVal::Int(sum)))
                        .map(|()| self.pc += 1)
                }
                Instr::LoopDecOrJump {
                    rem_slot,
                    done_target,
                } => {
                    let rem = self.slots[*rem_slot]
                        .as_int()
                        .expect("typechecked loop counter");
                    if rem <= 0 {
                        self.pc = *done_target;
                    } else {
                        self.slots[*rem_slot] = OwnedVmVal::Int(rem - 1);
                        self.pc += 1;
                    }
                    Ok(())
                }
            };

            if let Err(err) = step_res {
                self.finished = true;
                return ExprStep::Err(err, used);
            }
        }

        self.finished = true;
        let result = self
            .stack
            .pop()
            .expect("typechecked program leaves one value")
            .into_val();
        debug_assert_eq!(result.ty(), program.signature.ret);
        if let Val::Str(ref s) = result
            && s.len() > budget.max_string_bytes
        {
            return ExprStep::Err(
                EvalError::StringTooLong {
                    len: s.len(),
                    limit: budget.max_string_bytes,
                },
                used,
            );
        }
        ExprStep::Done(result, used)
    }
}

fn eval_binary_owned(
    op: BinaryOp,
    lhs: OwnedVmVal,
    rhs: OwnedVmVal,
) -> Result<OwnedVmVal, EvalError> {
    match op {
        BinaryOp::Eq | BinaryOp::Ne => {
            let eq = match (lhs, rhs) {
                (OwnedVmVal::Int(a), OwnedVmVal::Int(b)) => a == b,
                (OwnedVmVal::Bool(a), OwnedVmVal::Bool(b)) => a == b,
                (OwnedVmVal::Str(a), OwnedVmVal::Str(b)) => a == b,
                _ => unreachable!("typechecked equality"),
            };
            Ok(OwnedVmVal::Bool(if op == BinaryOp::Eq { eq } else { !eq }))
        }
        _ => {
            let a = lhs.as_int().expect("typechecked int");
            let b = rhs.as_int().expect("typechecked int");
            let mut dummy_steps = 0u32;
            match eval_binary(
                op,
                crate::vm::VmVal::Int(a),
                crate::vm::VmVal::Int(b),
                &mut dummy_steps,
                u32::MAX,
            )? {
                crate::vm::VmVal::Int(v) => Ok(OwnedVmVal::Int(v)),
                crate::vm::VmVal::Bool(v) => Ok(OwnedVmVal::Bool(v)),
                crate::vm::VmVal::Str(_) => unreachable!(),
            }
        }
    }
}

fn eval_builtin_owned(builtin: Builtin, stack: &mut Vec<OwnedVmVal>) -> Result<i64, EvalError> {
    let arity = match builtin {
        Builtin::U8
        | Builtin::I8
        | Builtin::U16
        | Builtin::I16
        | Builtin::U32
        | Builtin::I32
        | Builtin::Abs => 1,
        Builtin::ShrU16
        | Builtin::ShrU32
        | Builtin::AddSat
        | Builtin::SubSat
        | Builtin::SubSatU
        | Builtin::MulSat
        | Builtin::Min
        | Builtin::Max => 2,
        Builtin::Clamp | Builtin::DivOr | Builtin::MulDiv => 3,
    };
    let start = stack.len() - arity;
    let mut tmp: Vec<crate::vm::VmVal<'static>> = Vec::with_capacity(arity);
    for val in stack.drain(start..) {
        tmp.push(crate::vm::VmVal::Int(
            val.as_int().expect("typechecked int"),
        ));
    }
    eval_builtin(builtin, &mut tmp)
}
