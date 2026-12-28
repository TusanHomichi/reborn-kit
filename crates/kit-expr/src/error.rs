//! Compile-time and runtime errors for `kit-expr`.

use crate::ty::ValTy;
use kit_diag::Span;
use std::fmt;

/// Why compiling an expression failed.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum CompileErrorKind {
    /// Unexpected character or malformed literal.
    Lex(String),
    /// Unexpected token or grammar violation.
    Syntax(String),
    /// Expression exceeded compile-time length, depth, node, or loop limits.
    LimitExceeded {
        /// Which limit was exceeded.
        limit: &'static str,
        /// Observed count.
        found: usize,
        /// Allowed maximum.
        max: usize,
    },
    /// Reference to an undeclared variable, with optional closest-match hint.
    UnknownVar {
        /// Name written in source.
        name: String,
        /// Closest declared parameter or local binding, if any.
        suggestion: Option<String>,
    },
    /// Call to an unknown built-in or host function.
    UnknownFunction {
        /// Name written in source.
        name: String,
        /// Closest known function name, if any.
        suggestion: Option<String>,
    },
    /// Wrong argument count for a built-in or host function.
    WrongArity {
        /// Function name.
        name: String,
        /// Expected argument count.
        expected: usize,
        /// Actual argument count.
        found: usize,
    },
    /// Static type mismatch.
    TypeMismatch {
        /// What construct required `expected`.
        context: &'static str,
        /// Expected type.
        expected: ValTy,
        /// Actual type.
        found: ValTy,
    },
    /// Invalid static argument (for example non-constant `sum` bound or unsorted
    /// lookup table keys).
    InvalidStaticArg(String),
}

/// Located compile-time failure inside an expression source string.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CompileError {
    /// Byte span in the expression text.
    pub span: Span,
    /// Structured error kind.
    pub kind: CompileErrorKind,
}

impl CompileError {
    /// Constructs a located error.
    #[must_use]
    pub fn new(span: Span, kind: CompileErrorKind) -> Self {
        Self { span, kind }
    }
}

impl fmt::Display for CompileErrorKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Lex(msg) => write!(f, "lexical error: {msg}"),
            Self::Syntax(msg) => write!(f, "syntax error: {msg}"),
            Self::LimitExceeded { limit, found, max } => {
                write!(f, "expression {limit} exceeded ({found} > {max})")
            }
            Self::UnknownVar { name, suggestion } => match suggestion {
                Some(hint) => write!(f, "unknown variable `{name}` (did you mean `{hint}`?)"),
                None => write!(f, "unknown variable `{name}`"),
            },
            Self::UnknownFunction { name, suggestion } => match suggestion {
                Some(hint) => write!(f, "unknown function `{name}` (did you mean `{hint}`?)"),
                None => write!(f, "unknown function `{name}`"),
            },
            Self::WrongArity {
                name,
                expected,
                found,
            } => write!(
                f,
                "function `{name}` expects {expected} argument(s), found {found}"
            ),
            Self::TypeMismatch {
                context,
                expected,
                found,
            } => write!(f, "{context}: expected `{expected}`, found `{found}`"),
            Self::InvalidStaticArg(msg) => write!(f, "invalid argument: {msg}"),
        }
    }
}

impl fmt::Display for CompileError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "{} (bytes {}..{})",
            self.kind, self.span.start, self.span.end
        )
    }
}

impl std::error::Error for CompileError {}

/// Deterministic runtime evaluation failure.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum EvalError {
    /// Supplied argument count did not match the compiled [`crate::Signature`].
    WrongInputCount {
        /// Expected count.
        expected: usize,
        /// Supplied count.
        found: usize,
    },
    /// Supplied input value had the wrong type.
    InputTypeMismatch {
        /// Parameter index.
        index: usize,
        /// Expected type.
        expected: ValTy,
        /// Actual type.
        found: ValTy,
    },
    /// Evaluation exhausted its deterministic [`crate::EvalBudget`].
    BudgetExhausted {
        /// Maximum steps allowed.
        limit: u32,
    },
    /// Division or remainder by zero.
    DivisionByZero,
    /// Checked integer overflow (or `i64::MIN / -1`).
    IntegerOverflow,
    /// Invalid bit-shift count (negative or `>= 64`).
    InvalidShift {
        /// Shift count observed.
        shift: i64,
    },
    /// `clamp(x, lo, hi)` called with `lo > hi`.
    InvalidClampBounds {
        /// Lower bound.
        lo: i64,
        /// Upper bound.
        hi: i64,
    },
    /// Host function call failed or returned the wrong type.
    HostError {
        /// Host function name.
        name: String,
        /// Failure detail.
        message: String,
    },
    /// Evaluation stack depth exceeded configured limit.
    StackOverflow,
    /// An input or host-returned string exceeded `EvalBudget::max_string_bytes`.
    StringTooLong {
        /// Observed byte length.
        len: usize,
        /// Configured maximum byte length.
        limit: usize,
    },
    /// A resumable [`crate::ExprRunner`] was stepped after already reaching a
    /// terminal `Done` or `Err` state.
    AlreadyFinished,
}

impl fmt::Display for EvalError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::WrongInputCount { expected, found } => {
                write!(f, "expected {expected} input(s), got {found}")
            }
            Self::InputTypeMismatch {
                index,
                expected,
                found,
            } => write!(f, "input {index}: expected `{expected}`, got `{found}`"),
            Self::BudgetExhausted { limit } => {
                write!(f, "evaluation budget exhausted ({limit} steps)")
            }
            Self::DivisionByZero => f.write_str("division or remainder by zero"),
            Self::IntegerOverflow => f.write_str("checked integer overflow"),
            Self::InvalidShift { shift } => write!(f, "invalid shift count {shift}"),
            Self::InvalidClampBounds { lo, hi } => {
                write!(f, "invalid clamp bounds: lo ({lo}) > hi ({hi})")
            }
            Self::HostError { name, message } => {
                write!(f, "host function `{name}` failed: {message}")
            }
            Self::StackOverflow => f.write_str("evaluation stack overflow"),
            Self::StringTooLong { len, limit } => {
                write!(f, "string length {len} exceeds limit of {limit} bytes")
            }
            Self::AlreadyFinished => {
                f.write_str("resumable expression runner has already finished")
            }
        }
    }
}

impl std::error::Error for EvalError {}
