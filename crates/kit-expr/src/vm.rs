//! Deterministic, bounded bytecode VM for [`Program`].

use crate::ast::{BinaryOp, UnaryOp};
use crate::compiler::{Builtin, Instr, Program};
use crate::error::EvalError;
use crate::ty::{Val, ValTy};
use std::sync::Arc;

/// Deterministic resource budget for one [`eval`] / [`eval_with_host`] /
/// [`crate::CompiledRuleTable::eval_first`] call.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct EvalBudget {
    /// Maximum instruction, string-comparison, and host-call steps permitted.
    pub max_steps: u32,
    /// Maximum operand stack depth permitted.
    pub max_stack: usize,
    /// Maximum byte length permitted for any input or host-returned string.
    pub max_string_bytes: usize,
}

impl Default for EvalBudget {
    fn default() -> Self {
        Self {
            max_steps: 4096,
            max_stack: 128,
            max_string_bytes: 4096,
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

/// Zero-copy string representation inside the VM so input and constant strings
/// are never cloned across slot loads or rule-table predicates, and host-owned
/// strings clone in O(1).
#[derive(Debug, Clone)]
pub(crate) enum VmStr<'a> {
    Borrowed(&'a str),
    Owned(Arc<str>),
}

impl VmStr<'_> {
    pub(crate) fn as_str(&self) -> &str {
        match self {
            Self::Borrowed(s) => s,
            Self::Owned(s) => s,
        }
    }
}

#[derive(Debug, Clone)]
pub(crate) enum VmVal<'a> {
    Int(i64),
    Bool(bool),
    Str(VmStr<'a>),
}

impl<'a> VmVal<'a> {
    fn from_input(val: &'a Val) -> Self {
        match val {
            Val::Int(n) => Self::Int(*n),
            Val::Bool(b) => Self::Bool(*b),
            Val::Str(s) => Self::Str(VmStr::Borrowed(s.as_str())),
        }
    }

    fn from_host(val: Val) -> Self {
        match val {
            Val::Int(n) => Self::Int(n),
            Val::Bool(b) => Self::Bool(b),
            Val::Str(s) => Self::Str(VmStr::Owned(Arc::from(s))),
        }
    }

    fn into_val(self) -> Val {
        match self {
            Self::Int(n) => Val::Int(n),
            Self::Bool(b) => Val::Bool(b),
            Self::Str(VmStr::Borrowed(s)) => Val::Str(s.to_owned()),
            Self::Str(VmStr::Owned(s)) => Val::Str(s.to_string()),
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

pub(crate) fn validate_inputs(
    params: &[(String, ValTy)],
    inputs: &[Val],
    budget: EvalBudget,
) -> Result<(), EvalError> {
    if inputs.len() != params.len() {
        return Err(EvalError::WrongInputCount {
            expected: params.len(),
            found: inputs.len(),
        });
    }
    for (index, (val, (_, expected))) in inputs.iter().zip(params).enumerate() {
        if val.ty() != *expected {
            return Err(EvalError::InputTypeMismatch {
                index,
                expected: *expected,
                found: val.ty(),
            });
        }
        if let Val::Str(s) = val
            && s.len() > budget.max_string_bytes
        {
            return Err(EvalError::StringTooLong {
                len: s.len(),
                limit: budget.max_string_bytes,
            });
        }
    }
    Ok(())
}

/// Evaluates a pure compiled [`Program`] (with no host functions).
///
/// # Errors
///
/// [`EvalError`] on input mismatch, oversized input strings, budget exhaustion,
/// division by zero, checked overflow, invalid shift, invalid clamp bounds, or
/// stack overflow.
pub fn eval(program: &Program, inputs: &[Val], budget: EvalBudget) -> Result<Val, EvalError> {
    eval_with_host(program, inputs, &mut NoHost, budget)
}

/// Evaluates a compiled [`Program`] with a caller-supplied [`HostEnv`].
///
/// If an error occurs after an earlier host call has already completed, side
/// effects of completed host calls (such as stateful RNG draws) are not rolled
/// back automatically; callers that want transactional rollback on error should
/// snapshot their host state before calling. Predictable stack overflows on the
/// current host call's return value are detected **before** invoking `host`.
///
/// # Errors
///
/// As [`eval`], plus [`EvalError::HostError`] when a host callback fails or
/// returns a value whose runtime type disagrees with its registered signature,
/// or [`EvalError::StringTooLong`] if a host-returned string exceeds
/// `budget.max_string_bytes`.
pub fn eval_with_host(
    program: &Program,
    inputs: &[Val],
    host: &mut dyn HostEnv,
    budget: EvalBudget,
) -> Result<Val, EvalError> {
    eval_with_host_counted(program, inputs, host, budget).0
}

/// Evaluates a compiled [`Program`] with `host` and returns `(result, steps_used)`
/// on **both** success and failure so embedding runtimes (such as `kit-script`)
/// can always charge exact expression execution cost against a shared per-tick
/// budget.
pub fn eval_with_host_counted(
    program: &Program,
    inputs: &[Val],
    host: &mut dyn HostEnv,
    budget: EvalBudget,
) -> (Result<Val, EvalError>, u32) {
    if let Err(err) = validate_inputs(&program.signature.params, inputs, budget) {
        return (Err(err), 0);
    }
    let mut steps = 0u32;
    let res = eval_with_host_validated(program, inputs, host, budget, &mut steps);
    (res, steps)
}

fn charge_steps(steps: &mut u32, cost: u32, limit: u32) -> Result<(), EvalError> {
    let Some(next) = steps.checked_add(cost) else {
        return Err(EvalError::BudgetExhausted { limit });
    };
    if next > limit {
        return Err(EvalError::BudgetExhausted { limit });
    }
    *steps = next;
    Ok(())
}

fn push_val<'a>(
    stack: &mut Vec<VmVal<'a>>,
    val: VmVal<'a>,
    max_stack: usize,
) -> Result<(), EvalError> {
    if stack.len() >= max_stack {
        return Err(EvalError::StackOverflow);
    }
    stack.push(val);
    Ok(())
}

pub(crate) fn eval_with_host_validated<'a>(
    program: &'a Program,
    inputs: &'a [Val],
    host: &mut dyn HostEnv,
    budget: EvalBudget,
    steps: &mut u32,
) -> Result<Val, EvalError> {
    let mut slots: Vec<VmVal<'a>> = Vec::with_capacity(program.slot_count);
    slots.extend(inputs.iter().map(VmVal::from_input));
    slots.resize(program.slot_count, VmVal::Int(0));

    let mut stack: Vec<VmVal<'a>> = Vec::with_capacity(16);
    let mut pc: usize = 0;

    while pc < program.code.len() {
        charge_steps(steps, 1, budget.max_steps)?;
        match &program.code[pc] {
            Instr::PushInt(n) => {
                push_val(&mut stack, VmVal::Int(*n), budget.max_stack)?;
                pc += 1;
            }
            Instr::PushBool(b) => {
                push_val(&mut stack, VmVal::Bool(*b), budget.max_stack)?;
                pc += 1;
            }
            Instr::PushStr(idx) => {
                push_val(
                    &mut stack,
                    VmVal::Str(VmStr::Borrowed(program.strings[*idx].as_str())),
                    budget.max_stack,
                )?;
                pc += 1;
            }
            Instr::LoadSlot(slot) => {
                push_val(&mut stack, slots[*slot].clone(), budget.max_stack)?;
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
                    (UnaryOp::Neg, VmVal::Int(n)) => {
                        VmVal::Int(n.checked_neg().ok_or(EvalError::IntegerOverflow)?)
                    }
                    (UnaryOp::BitNot, VmVal::Int(n)) => VmVal::Int(!n),
                    (UnaryOp::Not, VmVal::Bool(b)) => VmVal::Bool(!b),
                    _ => unreachable!("typechecked unary op"),
                };
                push_val(&mut stack, out, budget.max_stack)?;
                pc += 1;
            }
            Instr::Binary(op) => {
                let rhs = stack.pop().expect("typechecked stack");
                let lhs = stack.pop().expect("typechecked stack");
                let out = eval_binary(*op, lhs, rhs, steps, budget.max_steps)?;
                push_val(&mut stack, out, budget.max_stack)?;
                pc += 1;
            }
            Instr::Builtin(builtin) => {
                let out = eval_builtin(*builtin, &mut stack)?;
                push_val(&mut stack, VmVal::Int(out), budget.max_stack)?;
                pc += 1;
            }
            Instr::CallHost {
                index,
                arity,
                step_cost,
                ret,
            } => {
                // Charge remaining host cost (instruction itself already charged 1).
                if *step_cost > 1 {
                    charge_steps(steps, *step_cost - 1, budget.max_steps)?;
                }
                // Check post-call stack capacity BEFORE invoking host so a
                // zero-arg call cannot consume RNG before failing with StackOverflow.
                let start = stack.len() - *arity;
                if start >= budget.max_stack {
                    return Err(EvalError::StackOverflow);
                }
                let args: Vec<Val> = stack.drain(start..).map(VmVal::into_val).collect();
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
                if let Val::Str(ref s) = res
                    && s.len() > budget.max_string_bytes
                {
                    return Err(EvalError::StringTooLong {
                        len: s.len(),
                        limit: budget.max_string_bytes,
                    });
                }
                push_val(&mut stack, VmVal::from_host(res), budget.max_stack)?;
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
                    .and_then(VmVal::as_bool)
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
                    .and_then(VmVal::as_bool)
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
                push_val(&mut stack, VmVal::Int(out), budget.max_stack)?;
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
                push_val(&mut stack, VmVal::Int(sum), budget.max_stack)?;
                pc += 1;
            }
            Instr::LoopDecOrJump {
                rem_slot,
                done_target,
            } => {
                let rem = slots[*rem_slot].as_int().expect("typechecked loop counter");
                if rem <= 0 {
                    pc = *done_target;
                } else {
                    slots[*rem_slot] = VmVal::Int(rem - 1);
                    pc += 1;
                }
            }
        }
    }

    let result = stack
        .pop()
        .expect("typechecked program leaves one value")
        .into_val();
    debug_assert_eq!(result.ty(), program.signature.ret);
    Ok(result)
}

pub(crate) fn eval_binary<'a>(
    op: BinaryOp,
    lhs: VmVal<'a>,
    rhs: VmVal<'a>,
    steps: &mut u32,
    max_steps: u32,
) -> Result<VmVal<'a>, EvalError> {
    match op {
        BinaryOp::Eq | BinaryOp::Ne => {
            let eq = match (lhs, rhs) {
                (VmVal::Int(a), VmVal::Int(b)) => a == b,
                (VmVal::Bool(a), VmVal::Bool(b)) => a == b,
                (VmVal::Str(a), VmVal::Str(b)) => {
                    let sa = a.as_str();
                    let sb = b.as_str();
                    let extra = u32::try_from(sa.len().min(sb.len()) / 64).unwrap_or(u32::MAX);
                    if extra > 0 {
                        charge_steps(steps, extra, max_steps)?;
                    }
                    sa == sb
                }
                _ => unreachable!("typechecked equality"),
            };
            Ok(VmVal::Bool(if op == BinaryOp::Eq { eq } else { !eq }))
        }
        _ => {
            let a = lhs.as_int().expect("typechecked int");
            let b = rhs.as_int().expect("typechecked int");
            match op {
                BinaryOp::Lt => Ok(VmVal::Bool(a < b)),
                BinaryOp::Le => Ok(VmVal::Bool(a <= b)),
                BinaryOp::Gt => Ok(VmVal::Bool(a > b)),
                BinaryOp::Ge => Ok(VmVal::Bool(a >= b)),
                BinaryOp::BitOr => Ok(VmVal::Int(a | b)),
                BinaryOp::BitXor => Ok(VmVal::Int(a ^ b)),
                BinaryOp::BitAnd => Ok(VmVal::Int(a & b)),
                BinaryOp::Shl => {
                    let shift = validate_shift(b, 64)?;
                    Ok(VmVal::Int(a.wrapping_shl(shift)))
                }
                BinaryOp::Shr => {
                    let shift = validate_shift(b, 64)?;
                    Ok(VmVal::Int(a >> shift))
                }
                BinaryOp::Add => Ok(VmVal::Int(
                    a.checked_add(b).ok_or(EvalError::IntegerOverflow)?,
                )),
                BinaryOp::Sub => Ok(VmVal::Int(
                    a.checked_sub(b).ok_or(EvalError::IntegerOverflow)?,
                )),
                BinaryOp::Mul => Ok(VmVal::Int(
                    a.checked_mul(b).ok_or(EvalError::IntegerOverflow)?,
                )),
                BinaryOp::Div => {
                    if b == 0 {
                        return Err(EvalError::DivisionByZero);
                    }
                    Ok(VmVal::Int(
                        a.checked_div(b).ok_or(EvalError::IntegerOverflow)?,
                    ))
                }
                BinaryOp::Rem => {
                    if b == 0 {
                        return Err(EvalError::DivisionByZero);
                    }
                    Ok(VmVal::Int(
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

pub(crate) fn eval_builtin(builtin: Builtin, stack: &mut Vec<VmVal<'_>>) -> Result<i64, EvalError> {
    let pop_int =
        |s: &mut Vec<VmVal<'_>>| s.pop().and_then(|v| v.as_int()).expect("typechecked int");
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

pub(crate) fn eval_table(points: &[(i64, i64)], x: i64, interpolate: bool) -> i64 {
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
    // All three magnitudes fit in u64 (`<= 2^64 - 1`), so `dv_mag * dx` is
    // strictly below `2^128` and can never overflow `u128` across the full
    // `[i64::MIN, i64::MAX]` range.
    let dx = u128::from(x.abs_diff(k0));
    let span = u128::from(k1.abs_diff(k0));
    let dv_mag = u128::from(v1.abs_diff(v0));
    let delta = (dv_mag * dx) / span;
    // Exact integer linear interpolation with truncation toward v0.
    if v1 >= v0 {
        (i128::from(v0) + delta as i128) as i64
    } else {
        (i128::from(v0) - delta as i128) as i64
    }
}
