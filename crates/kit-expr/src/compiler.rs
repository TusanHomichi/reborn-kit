//! Static type-checker and bytecode compiler for `kit-expr`.

use crate::ast::{BinaryOp, Expr, ExprKind, UnaryOp};
use crate::error::{CompileError, CompileErrorKind};
use crate::parser::parse_expr;
use crate::ty::{HostRegistry, Signature, ValTy};
use kit_diag::Span;
use kit_diag::suggest::closest;

/// Compile-time safety bounds for parsing and lowering expressions.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CompileLimits {
    /// Maximum source length in bytes.
    pub max_source_bytes: usize,
    /// Maximum decoded string literal byte length.
    pub max_string_bytes: usize,
    /// Maximum AST node count.
    pub max_ast_nodes: usize,
    /// Maximum AST nesting depth (both parser recursion and AST height).
    pub max_ast_depth: usize,
    /// Maximum static iteration count for `sum(N, body)`.
    pub max_loop_iters: u32,
    /// Maximum number of `(key, value)` entries in a `lookup`/`lerp_table` call.
    pub max_table_points: usize,
    /// Maximum compiled bytecode instructions (also caps total compiler work).
    pub max_instructions: usize,
}

impl Default for CompileLimits {
    fn default() -> Self {
        Self {
            max_source_bytes: 16 * 1024,
            max_string_bytes: 4096,
            max_ast_nodes: 512,
            max_ast_depth: 32,
            max_loop_iters: 64,
            max_table_points: 128,
            max_instructions: 2048,
        }
    }
}

/// Built-in deterministic intrinsics supported by the VM.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Builtin {
    U8,
    I8,
    U16,
    I16,
    U32,
    I32,
    ShrU16,
    ShrU32,
    AddSat,
    SubSat,
    SubSatU,
    MulSat,
    Min,
    Max,
    Clamp,
    Abs,
    DivOr,
    MulDiv,
}

pub(crate) const BUILTIN_NAMES: &[&str] = &[
    "u8",
    "i8",
    "u16",
    "i16",
    "u32",
    "i32",
    "shr_u16",
    "shr_u32",
    "add_sat",
    "sub_sat",
    "sub_sat_u",
    "mul_sat",
    "min",
    "max",
    "clamp",
    "abs",
    "div_or",
    "mul_div",
    "sum",
    "lookup",
    "lerp_table",
];

fn lookup_builtin(name: &str) -> Option<(Builtin, usize)> {
    match name {
        "u8" => Some((Builtin::U8, 1)),
        "i8" => Some((Builtin::I8, 1)),
        "u16" => Some((Builtin::U16, 1)),
        "i16" => Some((Builtin::I16, 1)),
        "u32" => Some((Builtin::U32, 1)),
        "i32" => Some((Builtin::I32, 1)),
        "shr_u16" => Some((Builtin::ShrU16, 2)),
        "shr_u32" => Some((Builtin::ShrU32, 2)),
        "add_sat" => Some((Builtin::AddSat, 2)),
        "sub_sat" => Some((Builtin::SubSat, 2)),
        "sub_sat_u" => Some((Builtin::SubSatU, 2)),
        "mul_sat" => Some((Builtin::MulSat, 2)),
        "min" => Some((Builtin::Min, 2)),
        "max" => Some((Builtin::Max, 2)),
        "clamp" => Some((Builtin::Clamp, 3)),
        "abs" => Some((Builtin::Abs, 1)),
        "div_or" => Some((Builtin::DivOr, 3)),
        "mul_div" => Some((Builtin::MulDiv, 3)),
        _ => None,
    }
}

/// Flat VM instruction.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Instr {
    PushInt(i64),
    PushBool(bool),
    PushStr(usize),
    LoadSlot(usize),
    StoreSlot(usize),
    Unary(UnaryOp),
    Binary(BinaryOp),
    Builtin(Builtin),
    CallHost {
        index: usize,
        arity: usize,
        step_cost: u32,
        ret: ValTy,
    },
    /// Jump to `target` if top-of-stack is `false` (pops condition).
    JumpIfFalse(usize),
    /// Jump to `target` if top-of-stack is `true` (leaves `true` on stack,
    /// otherwise pops `false`) for short-circuit `||`.
    JumpIfTrueKeep(usize),
    /// Jump to `target` if top-of-stack is `false` (leaves `false` on stack,
    /// otherwise pops `true`) for short-circuit `&&`.
    JumpIfFalseKeep(usize),
    /// Unconditional jump.
    Jump(usize),
    /// Piecewise table lookup (`interpolate == false`) or linear interpolation
    /// (`interpolate == true`) against `tables[table_index]`.
    TableLookup {
        table_index: usize,
        interpolate: bool,
    },
    /// Checked addition of top two stack ints (used by `sum` accumulator).
    AccumAdd,
    /// If `slots[rem_slot] == 0`, jump to `done_target`; otherwise decrement
    /// `slots[rem_slot]` by 1 and fall through into the loop body.
    LoopDecOrJump {
        rem_slot: usize,
        done_target: usize,
    },
}

/// Compiled, statically typed bytecode program ready for fast deterministic
/// evaluation via [`crate::eval`] / [`crate::eval_with_host`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Program {
    pub(crate) signature: Signature,
    pub(crate) slot_count: usize,
    pub(crate) strings: Vec<String>,
    pub(crate) tables: Vec<Vec<(i64, i64)>>,
    pub(crate) host_names: Vec<String>,
    pub(crate) code: Vec<Instr>,
}

impl Program {
    /// Declared input/output [`Signature`] of this program.
    #[must_use]
    pub fn signature(&self) -> &Signature {
        &self.signature
    }

    /// Number of compiled bytecode instructions.
    #[must_use]
    pub fn instruction_count(&self) -> usize {
        self.code.len()
    }

    /// Total byte size of string constants stored in this program.
    #[must_use]
    pub fn string_bytes(&self) -> usize {
        self.strings.iter().map(String::len).sum()
    }

    /// Maximum byte size of any single string constant stored in this program.
    #[must_use]
    pub fn max_string_bytes(&self) -> usize {
        self.strings.iter().map(String::len).max().unwrap_or(0)
    }

    /// Total number of `(key, value)` table points stored in this program.
    #[must_use]
    pub fn table_point_count(&self) -> usize {
        self.tables.iter().map(Vec::len).sum()
    }
}

/// Parses, type-checks, and compiles `src` against `signature` and `hosts`.
///
/// # Errors
///
/// Located [`CompileError`] on syntax, limit, scope, type, or static-argument
/// failures.
pub fn compile(
    src: &str,
    signature: &Signature,
    hosts: &HostRegistry,
    limits: &CompileLimits,
) -> Result<Program, CompileError> {
    let ast = parse_expr(src, limits)?;
    let mut compiler = Compiler {
        signature,
        hosts,
        limits,
        locals: Vec::new(),
        next_slot: signature.params.len(),
        max_slots: signature.params.len(),
        strings: Vec::new(),
        tables: Vec::new(),
        code: Vec::new(),
        emitted_total: 0,
    };
    let actual_ty = compiler.compile_expr(&ast)?;
    if actual_ty != signature.ret {
        return Err(CompileError::new(
            ast.span,
            CompileErrorKind::TypeMismatch {
                context: "expression return value",
                expected: signature.ret,
                found: actual_ty,
            },
        ));
    }
    let host_names = hosts.names().map(str::to_owned).collect();
    Ok(Program {
        signature: signature.clone(),
        slot_count: compiler.max_slots,
        strings: compiler.strings,
        tables: compiler.tables,
        host_names,
        code: compiler.code,
    })
}

struct Compiler<'a> {
    signature: &'a Signature,
    hosts: &'a HostRegistry,
    limits: &'a CompileLimits,
    /// Active lexical `let` bindings `(name, slot, type)`.
    locals: Vec<(String, usize, ValTy)>,
    next_slot: usize,
    max_slots: usize,
    strings: Vec<String>,
    tables: Vec<Vec<(i64, i64)>>,
    code: Vec<Instr>,
    emitted_total: usize,
}

impl Compiler<'_> {
    fn emit(&mut self, span: Span, instr: Instr) -> Result<usize, CompileError> {
        let next_total = self.emitted_total.saturating_add(1);
        if next_total > self.limits.max_instructions {
            return Err(CompileError::new(
                span,
                CompileErrorKind::LimitExceeded {
                    limit: "compiled instruction count",
                    found: next_total,
                    max: self.limits.max_instructions,
                },
            ));
        }
        self.emitted_total = next_total;
        let idx = self.code.len();
        self.code.push(instr);
        Ok(idx)
    }

    fn alloc_slot(&mut self) -> usize {
        let slot = self.next_slot;
        self.next_slot += 1;
        if self.next_slot > self.max_slots {
            self.max_slots = self.next_slot;
        }
        slot
    }

    fn resolve_var(&self, name: &str) -> Option<(usize, ValTy)> {
        if let Some((_, slot, ty)) = self.locals.iter().rev().find(|(n, _, _)| n == name) {
            return Some((*slot, *ty));
        }
        self.signature.find_param(name)
    }

    fn all_var_names(&self) -> Vec<&str> {
        let mut names: Vec<&str> = self
            .signature
            .params
            .iter()
            .map(|(n, _)| n.as_str())
            .collect();
        names.extend(self.locals.iter().map(|(n, _, _)| n.as_str()));
        names
    }

    fn compile_expr(&mut self, expr: &Expr) -> Result<ValTy, CompileError> {
        match &expr.kind {
            ExprKind::Int(v) => {
                self.emit(expr.span, Instr::PushInt(*v))?;
                Ok(ValTy::Int)
            }
            ExprKind::Bool(b) => {
                self.emit(expr.span, Instr::PushBool(*b))?;
                Ok(ValTy::Bool)
            }
            ExprKind::Str(s) => {
                let idx = self.strings.len();
                self.strings.push(s.clone());
                self.emit(expr.span, Instr::PushStr(idx))?;
                Ok(ValTy::Str)
            }
            ExprKind::Var(name) => {
                let Some((slot, ty)) = self.resolve_var(name) else {
                    let candidates = self.all_var_names();
                    let suggestion = closest(name, candidates.iter().copied()).map(str::to_owned);
                    return Err(CompileError::new(
                        expr.span,
                        CompileErrorKind::UnknownVar {
                            name: name.clone(),
                            suggestion,
                        },
                    ));
                };
                self.emit(expr.span, Instr::LoadSlot(slot))?;
                Ok(ty)
            }
            ExprKind::Unary { op, expr: inner } => {
                let inner_ty = self.compile_expr(inner)?;
                let expected = match op {
                    UnaryOp::Neg | UnaryOp::BitNot => ValTy::Int,
                    UnaryOp::Not => ValTy::Bool,
                };
                if inner_ty != expected {
                    return Err(CompileError::new(
                        inner.span,
                        CompileErrorKind::TypeMismatch {
                            context: "unary operand",
                            expected,
                            found: inner_ty,
                        },
                    ));
                }
                self.emit(expr.span, Instr::Unary(*op))?;
                Ok(expected)
            }
            ExprKind::Binary { op, lhs, rhs } => self.compile_binary(expr.span, *op, lhs, rhs),
            ExprKind::If {
                cond,
                then_branch,
                else_branch,
            } => {
                let cond_ty = self.compile_expr(cond)?;
                if cond_ty != ValTy::Bool {
                    return Err(CompileError::new(
                        cond.span,
                        CompileErrorKind::TypeMismatch {
                            context: "`if` condition",
                            expected: ValTy::Bool,
                            found: cond_ty,
                        },
                    ));
                }
                let j_false = self.emit(expr.span, Instr::JumpIfFalse(0))?;
                let then_ty = self.compile_expr(then_branch)?;
                let j_end = self.emit(expr.span, Instr::Jump(0))?;
                let else_start = self.code.len();
                self.code[j_false] = Instr::JumpIfFalse(else_start);
                let else_ty = self.compile_expr(else_branch)?;
                if else_ty != then_ty {
                    return Err(CompileError::new(
                        else_branch.span,
                        CompileErrorKind::TypeMismatch {
                            context: "`else` branch",
                            expected: then_ty,
                            found: else_ty,
                        },
                    ));
                }
                let end = self.code.len();
                self.code[j_end] = Instr::Jump(end);
                Ok(then_ty)
            }
            ExprKind::Let { name, value, body } => {
                let val_ty = self.compile_expr(value)?;
                let saved_slot = self.next_slot;
                let slot = self.alloc_slot();
                self.emit(expr.span, Instr::StoreSlot(slot))?;
                self.locals.push((name.clone(), slot, val_ty));
                let body_ty = self.compile_expr(body)?;
                self.locals.pop();
                self.next_slot = saved_slot;
                Ok(body_ty)
            }
            ExprKind::Call { name, args } => self.compile_call(expr.span, name, args),
        }
    }

    fn compile_binary(
        &mut self,
        span: Span,
        op: BinaryOp,
        lhs: &Expr,
        rhs: &Expr,
    ) -> Result<ValTy, CompileError> {
        match op {
            BinaryOp::Or => {
                let lt = self.compile_expr(lhs)?;
                if lt != ValTy::Bool {
                    return Err(CompileError::new(
                        lhs.span,
                        CompileErrorKind::TypeMismatch {
                            context: "`||` left operand",
                            expected: ValTy::Bool,
                            found: lt,
                        },
                    ));
                }
                let j = self.emit(span, Instr::JumpIfTrueKeep(0))?;
                let rt = self.compile_expr(rhs)?;
                if rt != ValTy::Bool {
                    return Err(CompileError::new(
                        rhs.span,
                        CompileErrorKind::TypeMismatch {
                            context: "`||` right operand",
                            expected: ValTy::Bool,
                            found: rt,
                        },
                    ));
                }
                let end = self.code.len();
                self.code[j] = Instr::JumpIfTrueKeep(end);
                Ok(ValTy::Bool)
            }
            BinaryOp::And => {
                let lt = self.compile_expr(lhs)?;
                if lt != ValTy::Bool {
                    return Err(CompileError::new(
                        lhs.span,
                        CompileErrorKind::TypeMismatch {
                            context: "`&&` left operand",
                            expected: ValTy::Bool,
                            found: lt,
                        },
                    ));
                }
                let j = self.emit(span, Instr::JumpIfFalseKeep(0))?;
                let rt = self.compile_expr(rhs)?;
                if rt != ValTy::Bool {
                    return Err(CompileError::new(
                        rhs.span,
                        CompileErrorKind::TypeMismatch {
                            context: "`&&` right operand",
                            expected: ValTy::Bool,
                            found: rt,
                        },
                    ));
                }
                let end = self.code.len();
                self.code[j] = Instr::JumpIfFalseKeep(end);
                Ok(ValTy::Bool)
            }
            BinaryOp::Eq | BinaryOp::Ne => {
                let lt = self.compile_expr(lhs)?;
                let rt = self.compile_expr(rhs)?;
                if lt != rt {
                    return Err(CompileError::new(
                        rhs.span,
                        CompileErrorKind::TypeMismatch {
                            context: "equality right operand",
                            expected: lt,
                            found: rt,
                        },
                    ));
                }
                self.emit(span, Instr::Binary(op))?;
                Ok(ValTy::Bool)
            }
            BinaryOp::Lt | BinaryOp::Le | BinaryOp::Gt | BinaryOp::Ge => {
                let lt = self.compile_expr(lhs)?;
                if lt != ValTy::Int {
                    return Err(CompileError::new(
                        lhs.span,
                        CompileErrorKind::TypeMismatch {
                            context: "comparison left operand",
                            expected: ValTy::Int,
                            found: lt,
                        },
                    ));
                }
                let rt = self.compile_expr(rhs)?;
                if rt != ValTy::Int {
                    return Err(CompileError::new(
                        rhs.span,
                        CompileErrorKind::TypeMismatch {
                            context: "comparison right operand",
                            expected: ValTy::Int,
                            found: rt,
                        },
                    ));
                }
                self.emit(span, Instr::Binary(op))?;
                Ok(ValTy::Bool)
            }
            _ => {
                let lt = self.compile_expr(lhs)?;
                if lt != ValTy::Int {
                    return Err(CompileError::new(
                        lhs.span,
                        CompileErrorKind::TypeMismatch {
                            context: "integer operator left operand",
                            expected: ValTy::Int,
                            found: lt,
                        },
                    ));
                }
                let rt = self.compile_expr(rhs)?;
                if rt != ValTy::Int {
                    return Err(CompileError::new(
                        rhs.span,
                        CompileErrorKind::TypeMismatch {
                            context: "integer operator right operand",
                            expected: ValTy::Int,
                            found: rt,
                        },
                    ));
                }
                self.emit(span, Instr::Binary(op))?;
                Ok(ValTy::Int)
            }
        }
    }

    fn compile_call(
        &mut self,
        span: Span,
        name: &str,
        args: &[Expr],
    ) -> Result<ValTy, CompileError> {
        if name == "sum" {
            return self.compile_sum(span, args);
        }
        if name == "lookup" || name == "lerp_table" {
            return self.compile_table(span, name, args, name == "lerp_table");
        }
        if let Some((builtin, arity)) = lookup_builtin(name) {
            if args.len() != arity {
                return Err(CompileError::new(
                    span,
                    CompileErrorKind::WrongArity {
                        name: name.to_owned(),
                        expected: arity,
                        found: args.len(),
                    },
                ));
            }
            for arg in args {
                let ty = self.compile_expr(arg)?;
                if ty != ValTy::Int {
                    return Err(CompileError::new(
                        arg.span,
                        CompileErrorKind::TypeMismatch {
                            context: "built-in argument",
                            expected: ValTy::Int,
                            found: ty,
                        },
                    ));
                }
            }
            self.emit(span, Instr::Builtin(builtin))?;
            return Ok(ValTy::Int);
        }
        if let Some((index, sig)) = self.hosts.get(name) {
            if args.len() != sig.params.len() {
                return Err(CompileError::new(
                    span,
                    CompileErrorKind::WrongArity {
                        name: name.to_owned(),
                        expected: sig.params.len(),
                        found: args.len(),
                    },
                ));
            }
            let expected_params = sig.params.clone();
            let step_cost = sig.step_cost;
            let ret = sig.ret;
            for (arg, expected) in args.iter().zip(expected_params) {
                let found = self.compile_expr(arg)?;
                if found != expected {
                    return Err(CompileError::new(
                        arg.span,
                        CompileErrorKind::TypeMismatch {
                            context: "host function argument",
                            expected,
                            found,
                        },
                    ));
                }
            }
            self.emit(
                span,
                Instr::CallHost {
                    index,
                    arity: args.len(),
                    step_cost,
                    ret,
                },
            )?;
            return Ok(ret);
        }

        let mut known: Vec<&str> = BUILTIN_NAMES.to_vec();
        known.extend(self.hosts.names());
        let suggestion = closest(name, known.iter().copied()).map(str::to_owned);
        Err(CompileError::new(
            span,
            CompileErrorKind::UnknownFunction {
                name: name.to_owned(),
                suggestion,
            },
        ))
    }

    /// `sum(count_const, body_expr)`: evaluates `body_expr` a static constant
    /// `count_const` times (`0..=max_loop_iters`) and returns the checked sum.
    fn compile_sum(&mut self, span: Span, args: &[Expr]) -> Result<ValTy, CompileError> {
        if args.len() != 2 {
            return Err(CompileError::new(
                span,
                CompileErrorKind::WrongArity {
                    name: "sum".to_owned(),
                    expected: 2,
                    found: args.len(),
                },
            ));
        }
        let count = match args[0].kind {
            ExprKind::Int(n) if n >= 0 => {
                let Ok(n_u32) = u32::try_from(n) else {
                    return Err(CompileError::new(
                        args[0].span,
                        CompileErrorKind::LimitExceeded {
                            limit: "sum iteration count",
                            found: usize::try_from(n).unwrap_or(usize::MAX),
                            max: self.limits.max_loop_iters as usize,
                        },
                    ));
                };
                if n_u32 > self.limits.max_loop_iters {
                    return Err(CompileError::new(
                        args[0].span,
                        CompileErrorKind::LimitExceeded {
                            limit: "sum iteration count",
                            found: n_u32 as usize,
                            max: self.limits.max_loop_iters as usize,
                        },
                    ));
                }
                n_u32
            }
            _ => {
                return Err(CompileError::new(
                    args[0].span,
                    CompileErrorKind::InvalidStaticArg(
                        "`sum` count must be a non-negative integer literal".to_owned(),
                    ),
                ));
            }
        };

        // Lower `sum(count, body)` to a counted bytecode loop so `body` is
        // compiled exactly once in O(|body|) time and space regardless of
        // nesting or `count`, while runtime `EvalBudget` bounds every iteration.
        let saved_slot = self.next_slot;
        let acc_slot = self.alloc_slot();
        let rem_slot = self.alloc_slot();

        self.emit(span, Instr::PushInt(0))?;
        self.emit(span, Instr::StoreSlot(acc_slot))?;
        self.emit(span, Instr::PushInt(i64::from(count)))?;
        self.emit(span, Instr::StoreSlot(rem_slot))?;

        let loop_head = self.emit(
            span,
            Instr::LoopDecOrJump {
                rem_slot,
                done_target: 0,
            },
        )?;
        let body_ty = self.compile_expr(&args[1])?;
        if body_ty != ValTy::Int {
            return Err(CompileError::new(
                args[1].span,
                CompileErrorKind::TypeMismatch {
                    context: "`sum` body",
                    expected: ValTy::Int,
                    found: body_ty,
                },
            ));
        }
        self.emit(span, Instr::LoadSlot(acc_slot))?;
        self.emit(span, Instr::AccumAdd)?;
        self.emit(span, Instr::StoreSlot(acc_slot))?;
        self.emit(span, Instr::Jump(loop_head))?;

        let done_target = self.code.len();
        self.code[loop_head] = Instr::LoopDecOrJump {
            rem_slot,
            done_target,
        };
        self.emit(span, Instr::LoadSlot(acc_slot))?;
        self.next_slot = saved_slot;
        Ok(ValTy::Int)
    }

    /// `lookup(x, k0, v0, k1, v1, ...)` or `lerp_table(x, k0, v0, ...)`.
    fn compile_table(
        &mut self,
        span: Span,
        name: &str,
        args: &[Expr],
        interpolate: bool,
    ) -> Result<ValTy, CompileError> {
        if args.len() < 3 || !(args.len() - 1).is_multiple_of(2) {
            return Err(CompileError::new(
                span,
                CompileErrorKind::InvalidStaticArg(format!(
                    "`{name}` requires input `x` followed by one or more constant `(key, value)` integer pairs"
                )),
            ));
        }
        let point_count = (args.len() - 1) / 2;
        if point_count > self.limits.max_table_points {
            return Err(CompileError::new(
                span,
                CompileErrorKind::LimitExceeded {
                    limit: "lookup table point count",
                    found: point_count,
                    max: self.limits.max_table_points,
                },
            ));
        }

        let x_ty = self.compile_expr(&args[0])?;
        if x_ty != ValTy::Int {
            return Err(CompileError::new(
                args[0].span,
                CompileErrorKind::TypeMismatch {
                    context: "table lookup key",
                    expected: ValTy::Int,
                    found: x_ty,
                },
            ));
        }

        let mut points = Vec::with_capacity(point_count);
        for pair in args[1..].as_chunks::<2>().0 {
            let k = const_int(&pair[0]).ok_or_else(|| {
                CompileError::new(
                    pair[0].span,
                    CompileErrorKind::InvalidStaticArg(
                        "table key must be an integer literal".to_owned(),
                    ),
                )
            })?;
            let v = const_int(&pair[1]).ok_or_else(|| {
                CompileError::new(
                    pair[1].span,
                    CompileErrorKind::InvalidStaticArg(
                        "table value must be an integer literal".to_owned(),
                    ),
                )
            })?;
            if let Some(&(prev_k, _)) = points.last()
                && k <= prev_k
            {
                return Err(CompileError::new(
                    pair[0].span,
                    CompileErrorKind::InvalidStaticArg(format!(
                        "table keys must be strictly ascending ({k} <= {prev_k})"
                    )),
                ));
            }
            points.push((k, v));
        }

        let table_index = self.tables.len();
        self.tables.push(points);
        self.emit(
            span,
            Instr::TableLookup {
                table_index,
                interpolate,
            },
        )?;
        Ok(ValTy::Int)
    }
}

fn const_int(expr: &Expr) -> Option<i64> {
    match &expr.kind {
        ExprKind::Int(n) => Some(*n),
        ExprKind::Unary {
            op: UnaryOp::Neg,
            expr,
        } => match expr.kind {
            ExprKind::Int(n) => n.checked_neg(),
            _ => None,
        },
        _ => None,
    }
}
