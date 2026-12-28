//! Deterministic, bounded bytecode VM for [`Program`].

use crate::ast::{BinaryOp, UnaryOp};
use crate::compiler::{Builtin, Instr, Program};
use crate::error::EvalError;
use crate::ty::Val;

/// Deterministic resource budget for one [`eval`] / [`eval_with_host`] call.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct EvalBudget {
    /// Maximum instruction + host-call steps permitted.
    pub max_steps: u32,
    /// Maximum operand stack depth permitted.
    pub max_stack: usize,
}

impl Default for EvalBudget {
    fn default() -> Self {
        Self {
            max_steps: 4096,
            max_stack: 128,
        }
    }
}

/// Host callback interface invoked for functions registered in
/// [`crate::HostRegistry`].
pub trait HostEnv {
    /// Evaluates host function `index` (matching the dense index returned by
    /// [`crate::HostRegistry::register`]) with typed positional `args`.
    ///
    /// # Errors
    ///
    /// Returns a human-readable error string wrapped as [`EvalError::HostError`].
    fn call(&mut self, index: usize, args: &[Val]) -> Result<Val, String>;
}

/// Empty host environment for pure expressions that call no host functions.
#[derive(Debug, Default, Clone, Copy)]
pub struct NoHost;

impl HostEnv for NoHost {
    fn call(&mut self, index: usize, _args: &[Val]) -> Result<Val, String> {
        Err(format!(
            "no host environment provided for function #{index}"
        ))
    }
}

/// Evaluates a pure compiled [`Program`] (with no host functions).
///
/// # Errors
///
/// [`EvalError`] on input mismatch, budget exhaustion, division by zero,
/// checked overflow, invalid shift, invalid clamp bounds, or stack overflow.
pub fn eval(program: &Program, inputs: &[Val], budget: EvalBudget) -> Result<Val, EvalError> {
    eval_with_host(program, inputs, &mut NoHost, budget)
}

/// Evaluates a compiled [`Program`] with a caller-supplied [`HostEnv`].
///
/// # Errors
///
/// As [`eval`], plus [`EvalError::HostError`] when a host callback fails or
/// returns a value whose runtime type disagrees with its registered signature.
pub fn eval_with_host(
    program: &Program,
    inputs: &[Val],
    host: &mut dyn HostEnv,
    budget: EvalBudget,
) -> Result<Val, EvalError> {
    let mut steps = 0u32;
    eval_with_host_steps(program, inputs, host, budget, &mut steps)
}

pub(crate) fn eval_with_host_steps(
    program: &Program,
    inputs: &[Val],
    host: &mut dyn HostEnv,
    budget: EvalBudget,
    steps: &mut u32,
) -> Result<Val, EvalError> {
    if inputs.len() != program.signature.params.len() {
        return Err(EvalError::WrongInputCount {
            expected: program.signature.params.len(),
            found: inputs.len(),
        });
    }
    for (index, (val, (_, expected))) in inputs.iter().zip(&program.signature.params).enumerate() {
        if val.ty() != *expected {
            return Err(EvalError::InputTypeMismatch {
                index,
                expected: *expected,
                found: val.ty(),
            });
        }
    }

    let mut slots: Vec<Val> = Vec::with_capacity(program.slot_count);
    slots.extend(inputs.iter().cloned());
    slots.resize(program.slot_count, Val::Int(0));

    let mut stack: Vec<Val> = Vec::with_capacity(16);
    let mut pc: usize = 0;

    let charge = |steps: &mut u32, cost: u32| -> Result<(), EvalError> {
        let next = steps.saturating_add(cost);
        if next > budget.max_steps {
            return Err(EvalError::BudgetExhausted {
                limit: budget.max_steps,
            });
        }
        *steps = next;
        Ok(())
    };

    let push = |stack: &mut Vec<Val>, val: Val| -> Result<(), EvalError> {
        if stack.len() >= budget.max_stack {
            return Err(EvalError::StackOverflow);
        }
        stack.push(val);
        Ok(())
    };

    while pc < program.code.len() {
        charge(steps, 1)?;
        match &program.code[pc] {
            Instr::PushInt(n) => {
                push(&mut stack, Val::Int(*n))?;
                pc += 1;
            }
            Instr::PushBool(b) => {
                push(&mut stack, Val::Bool(*b))?;
                pc += 1;
            }
            Instr::PushStr(idx) => {
                push(&mut stack, Val::Str(program.strings[*idx].clone()))?;
                pc += 1;
            }
            Instr::LoadSlot(slot) => {
                push(&mut stack, slots[*slot].clone())?;
                pc += 1;
            }
            Instr::StoreSlot(slot) => {
                let val = stack.pop().expect("typechecked stack");
                slots[*slot] = val;
                pc += 1;
            }
            Instr::Unary(op) => {
                let val = stack.pop().expect("typechecked stack");
                let out = match (op, val) {
                    (UnaryOp::Neg, Val::Int(n)) => {
                        Val::Int(n.checked_neg().ok_or(EvalError::IntegerOverflow)?)
                    }
                    (UnaryOp::BitNot, Val::Int(n)) => Val::Int(!n),
                    (UnaryOp::Not, Val::Bool(b)) => Val::Bool(!b),
                    _ => unreachable!("typechecked unary op"),
                };
                push(&mut stack, out)?;
                pc += 1;
            }
            Instr::Binary(op) => {
                let rhs = stack.pop().expect("typechecked stack");
                let lhs = stack.pop().expect("typechecked stack");
                let out = eval_binary(*op, lhs, rhs)?;
                push(&mut stack, out)?;
                pc += 1;
            }
            Instr::Builtin(builtin) => {
                let out = eval_builtin(*builtin, &mut stack)?;
                push(&mut stack, Val::Int(out))?;
                pc += 1;
            }
            Instr::CallHost {
                index,
                arity,
                step_cost,
                ret,
            } => {
                // Charge host cost (instruction itself already charged 1; add
                // remaining step_cost - 1 so total cost equals step_cost).
                if *step_cost > 1 {
                    charge(steps, *step_cost - 1)?;
                }
                let start = stack.len() - *arity;
                let args = stack.split_off(start);
                let res = host
                    .call(*index, &args)
                    .map_err(|message| EvalError::HostError {
                        name: program
                            .host_names
                            .get(*index)
                            .cloned()
                            .unwrap_or_else(|| format!("#{index}")),
                        message,
                    })?;
                if res.ty() != *ret {
                    return Err(EvalError::HostError {
                        name: program
                            .host_names
                            .get(*index)
                            .cloned()
                            .unwrap_or_else(|| format!("#{index}")),
                        message: format!("expected return type `{ret}`, got `{}`", res.ty()),
                    });
                }
                push(&mut stack, res)?;
                pc += 1;
            }
            Instr::JumpIfFalse(target) => {
                let cond = stack
                    .pop()
                    .and_then(|v| v.as_bool())
                    .expect("typechecked bool");
                if !cond {
                    pc = *target;
                } else {
                    pc += 1;
                }
            }
            Instr::JumpIfTrueKeep(target) => {
                let cond = stack
                    .last()
                    .and_then(Val::as_bool)
                    .expect("typechecked bool");
                if cond {
                    pc = *target;
                } else {
                    stack.pop();
                    pc += 1;
                }
            }
            Instr::JumpIfFalseKeep(target) => {
                let cond = stack
                    .last()
                    .and_then(Val::as_bool)
                    .expect("typechecked bool");
                if !cond {
                    pc = *target;
                } else {
                    stack.pop();
                    pc += 1;
                }
            }
            Instr::Jump(target) => {
                pc = *target;
            }
            Instr::TableLookup {
                table_index,
                interpolate,
            } => {
                let x = stack
                    .pop()
                    .and_then(|v| v.as_int())
                    .expect("typechecked int");
                let out = eval_table(&program.tables[*table_index], x, *interpolate);
                push(&mut stack, Val::Int(out))?;
                pc += 1;
            }
            Instr::AccumAdd => {
                let rhs = stack
                    .pop()
                    .and_then(|v| v.as_int())
                    .expect("typechecked int");
                let lhs = stack
                    .pop()
                    .and_then(|v| v.as_int())
                    .expect("typechecked int");
                let sum = lhs.checked_add(rhs).ok_or(EvalError::IntegerOverflow)?;
                push(&mut stack, Val::Int(sum))?;
                pc += 1;
            }
        }
    }

    let result = stack.pop().expect("typechecked program leaves one value");
    debug_assert_eq!(result.ty(), program.signature.ret);
    Ok(result)
}

fn eval_binary(op: BinaryOp, lhs: Val, rhs: Val) -> Result<Val, EvalError> {
    match op {
        BinaryOp::Eq => Ok(Val::Bool(lhs == rhs)),
        BinaryOp::Ne => Ok(Val::Bool(lhs != rhs)),
        _ => {
            let a = lhs.as_int().expect("typechecked int");
            let b = rhs.as_int().expect("typechecked int");
            match op {
                BinaryOp::Lt => Ok(Val::Bool(a < b)),
                BinaryOp::Le => Ok(Val::Bool(a <= b)),
                BinaryOp::Gt => Ok(Val::Bool(a > b)),
                BinaryOp::Ge => Ok(Val::Bool(a >= b)),
                BinaryOp::BitOr => Ok(Val::Int(a | b)),
                BinaryOp::BitXor => Ok(Val::Int(a ^ b)),
                BinaryOp::BitAnd => Ok(Val::Int(a & b)),
                BinaryOp::Shl => {
                    let shift = validate_shift(b, 64)?;
                    Ok(Val::Int(a.wrapping_shl(shift)))
                }
                BinaryOp::Shr => {
                    let shift = validate_shift(b, 64)?;
                    Ok(Val::Int(a >> shift))
                }
                BinaryOp::Add => Ok(Val::Int(
                    a.checked_add(b).ok_or(EvalError::IntegerOverflow)?,
                )),
                BinaryOp::Sub => Ok(Val::Int(
                    a.checked_sub(b).ok_or(EvalError::IntegerOverflow)?,
                )),
                BinaryOp::Mul => Ok(Val::Int(
                    a.checked_mul(b).ok_or(EvalError::IntegerOverflow)?,
                )),
                BinaryOp::Div => {
                    if b == 0 {
                        return Err(EvalError::DivisionByZero);
                    }
                    Ok(Val::Int(
                        a.checked_div(b).ok_or(EvalError::IntegerOverflow)?,
                    ))
                }
                BinaryOp::Rem => {
                    if b == 0 {
                        return Err(EvalError::DivisionByZero);
                    }
                    Ok(Val::Int(
                        a.checked_rem(b).ok_or(EvalError::IntegerOverflow)?,
                    ))
                }
                BinaryOp::Or | BinaryOp::And | BinaryOp::Eq | BinaryOp::Ne => {
                    unreachable!("handled earlier")
                }
            }
        }
    }
}

fn validate_shift(shift: i64, width: i64) -> Result<u32, EvalError> {
    if !(0..width).contains(&shift) {
        return Err(EvalError::InvalidShift { shift });
    }
    Ok(shift as u32)
}

fn eval_builtin(builtin: Builtin, stack: &mut Vec<Val>) -> Result<i64, EvalError> {
    let pop_int = |s: &mut Vec<Val>| s.pop().and_then(|v| v.as_int()).expect("typechecked int");
    match builtin {
        Builtin::U8 => Ok(i64::from(pop_int(stack) as u8)),
        Builtin::I8 => Ok(i64::from(pop_int(stack) as i8)),
        Builtin::U16 => Ok(i64::from(pop_int(stack) as u16)),
        Builtin::I16 => Ok(i64::from(pop_int(stack) as i16)),
        Builtin::U32 => Ok(i64::from(pop_int(stack) as u32)),
        Builtin::I32 => Ok(i64::from(pop_int(stack) as i32)),
        Builtin::ShrU16 => {
            let n = validate_shift(pop_int(stack), 16)?;
            let x = pop_int(stack) as u16;
            Ok(i64::from(x >> n))
        }
        Builtin::ShrU32 => {
            let n = validate_shift(pop_int(stack), 32)?;
            let x = pop_int(stack) as u32;
            Ok(i64::from(x >> n))
        }
        Builtin::AddSat => {
            let b = pop_int(stack);
            let a = pop_int(stack);
            Ok(a.saturating_add(b))
        }
        Builtin::SubSat => {
            let b = pop_int(stack);
            let a = pop_int(stack);
            Ok(a.saturating_sub(b))
        }
        Builtin::SubSatU => {
            let b = pop_int(stack);
            let a = pop_int(stack);
            Ok(a.saturating_sub(b).max(0))
        }
        Builtin::MulSat => {
            let b = pop_int(stack);
            let a = pop_int(stack);
            Ok(a.saturating_mul(b))
        }
        Builtin::Min => {
            let b = pop_int(stack);
            let a = pop_int(stack);
            Ok(a.min(b))
        }
        Builtin::Max => {
            let b = pop_int(stack);
            let a = pop_int(stack);
            Ok(a.max(b))
        }
        Builtin::Clamp => {
            let hi = pop_int(stack);
            let lo = pop_int(stack);
            let x = pop_int(stack);
            if lo > hi {
                return Err(EvalError::InvalidClampBounds { lo, hi });
            }
            Ok(x.clamp(lo, hi))
        }
        Builtin::Abs => pop_int(stack)
            .checked_abs()
            .ok_or(EvalError::IntegerOverflow),
        Builtin::DivOr => {
            let fallback = pop_int(stack);
            let b = pop_int(stack);
            let a = pop_int(stack);
            if b == 0 {
                Ok(fallback)
            } else {
                a.checked_div(b).ok_or(EvalError::IntegerOverflow)
            }
        }
        Builtin::MulDiv => {
            let d = pop_int(stack);
            let b = pop_int(stack);
            let a = pop_int(stack);
            if d == 0 {
                return Err(EvalError::DivisionByZero);
            }
            let num = i128::from(a) * i128::from(b);
            let q = num / i128::from(d);
            i64::try_from(q).map_err(|_| EvalError::IntegerOverflow)
        }
    }
}

fn eval_table(points: &[(i64, i64)], x: i64, interpolate: bool) -> i64 {
    debug_assert!(!points.is_empty());
    if x <= points[0].0 {
        return points[0].1;
    }
    let last = points[points.len() - 1];
    if x >= last.0 {
        return last.1;
    }
    // Binary search for largest index `i` with `points[i].0 <= x`.
    let idx = points.partition_point(|&(k, _)| k <= x) - 1;
    let (k0, v0) = points[idx];
    if !interpolate || x == k0 {
        return v0;
    }
    let (k1, v1) = points[idx + 1];
    let dx = i128::from(x) - i128::from(k0);
    let span = i128::from(k1) - i128::from(k0);
    let dv = i128::from(v1) - i128::from(v0);
    // Exact integer linear interpolation with truncation toward v0.
    (i128::from(v0) + (dv * dx) / span) as i64
}
