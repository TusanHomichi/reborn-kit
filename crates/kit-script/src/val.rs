//! Compact, deterministic value representation for `kit-script`.

use kit_expr::Val as ExprVal;
use std::sync::Arc;

/// Runtime value stored on the coroutine stack and in local slots.
///
/// Strings use [`Arc<str>`] so duplicating values across locals, stack ops, and
/// signals is `O(1)` without heap cloning.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ScriptVal {
    /// Empty unit result.
    Unit,
    /// Boolean truth value.
    Bool(bool),
    /// 64-bit signed integer.
    Int(i64),
    /// Immutable UTF-8 string.
    Str(Arc<str>),
}

impl ScriptVal {
    /// Constructs a [`ScriptVal::Str`] from a string slice or owned string.
    #[must_use]
    pub fn str(s: impl Into<Arc<str>>) -> Self {
        Self::Str(s.into())
    }

    /// Extracts an `i64` if this is [`ScriptVal::Int`].
    #[must_use]
    pub const fn as_int(&self) -> Option<i64> {
        match self {
            Self::Int(n) => Some(*n),
            _ => None,
        }
    }

    /// Extracts a `bool` if this is [`ScriptVal::Bool`].
    #[must_use]
    pub const fn as_bool(&self) -> Option<bool> {
        match self {
            Self::Bool(b) => Some(*b),
            _ => None,
        }
    }

    /// Extracts a `&str` if this is [`ScriptVal::Str`].
    #[must_use]
    pub fn as_str(&self) -> Option<&str> {
        match self {
            Self::Str(s) => Some(s),
            _ => None,
        }
    }

    /// Byte length if this is [`ScriptVal::Str`], else `0`.
    #[must_use]
    pub fn string_len(&self) -> usize {
        match self {
            Self::Str(s) => s.len(),
            _ => 0,
        }
    }

    /// Converts into a [`kit_expr::Val`], returning `None` for [`ScriptVal::Unit`].
    #[must_use]
    pub fn to_expr_val(&self) -> Option<ExprVal> {
        match self {
            Self::Unit => None,
            Self::Bool(b) => Some(ExprVal::Bool(*b)),
            Self::Int(n) => Some(ExprVal::Int(*n)),
            Self::Str(s) => Some(ExprVal::Str(s.to_string())),
        }
    }

    /// Converts from a [`kit_expr::Val`].
    #[must_use]
    pub fn from_expr_val(val: ExprVal) -> Self {
        match val {
            ExprVal::Int(n) => Self::Int(n),
            ExprVal::Bool(b) => Self::Bool(b),
            ExprVal::Str(s) => Self::Str(Arc::from(s)),
        }
    }
}

impl From<i64> for ScriptVal {
    fn from(v: i64) -> Self {
        Self::Int(v)
    }
}

impl From<bool> for ScriptVal {
    fn from(v: bool) -> Self {
        Self::Bool(v)
    }
}

impl From<&str> for ScriptVal {
    fn from(v: &str) -> Self {
        Self::Str(Arc::from(v))
    }
}

impl From<String> for ScriptVal {
    fn from(v: String) -> Self {
        Self::Str(Arc::from(v))
    }
}
