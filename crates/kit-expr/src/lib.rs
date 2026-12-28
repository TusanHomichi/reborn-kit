//! Deterministic, bounded expression, formula, and rule-table engine.
//!
//! `kit-expr` lets games expose formulas, predicates, lookup curves, and
//! ordered decision rules as ordinary data in `kit-pack` documents without
//! embedding an untrusted scripting runtime or breaking unmodded oracle
//! parity:
//!
//! - **Compile at mount, evaluate fast:** expressions parse, type-check
//!   against a declared [`Signature`], and lower to compact bytecode
//!   ([`Program`]) at mount time with byte spans and closest-match hints.
//! - **Bit-exact integer semantics:** explicit signed/unsigned integer widths
//!   (`u8`, `i8`, `u16`, `i16`, `u32`, `i32`), wrapping/saturating/checked
//!   arithmetic, logical and arithmetic shifts, bounded `sum` loops, and
//!   piecewise integer lookup/interpolation tables. No floating point, no
//!   wall-clock time, no ambient I/O.
//! - **Explicit host functions:** host-provided pure queries and deterministic
//!   RNG draws declare typed signatures and explicit step costs charged
//!   against each evaluation's [`EvalBudget`].
//! - **Formula slots & rule tables:** [`FormulaCatalog`] validates pack
//!   overrides against declared game slots, leaving unoverridden slots on
//!   their native Rust defaults.

#![forbid(unsafe_code)]
#![warn(missing_docs)]

pub mod ast;
pub mod catalog;
pub mod compiler;
pub mod error;
mod lexer;
mod parser;
pub mod rules;
pub mod runner;
pub mod schema;
pub mod ty;
pub mod vm;

pub use catalog::{CompiledOverrides, FormulaCatalog, SlotOverrideError, SlotSpec};
pub use compiler::{CompileLimits, Program, compile};
pub use error::{CompileError, CompileErrorKind, EvalError};
pub use rules::{CompiledRule, CompiledRuleTable, RuleCompileError, RuleEntry, RuleTableLimits};
pub use runner::{ExprRunner, ExprStep};
pub use schema::{formula_overrides_schema, rule_entry_schema, rule_table_schema};
pub use ty::{HostFnSig, HostRegistry, Signature, Val, ValTy};
pub use vm::{EvalBudget, HostEnv, NoHost, eval, eval_with_host, eval_with_host_counted};
