//! Value types, function signatures, and typed host registries.

use crate::compiler::BUILTIN_NAMES;
use crate::lexer::is_valid_ident;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::fmt;

/// Static type of an expression value.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ValTy {
    /// Signed 64-bit integer (with explicit narrowing/wrapping intrinsics).
    Int,
    /// Boolean (`true` / `false`).
    Bool,
    /// UTF-8 string identifier/tag.
    Str,
}

impl fmt::Display for ValTy {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Int => "int",
            Self::Bool => "bool",
            Self::Str => "str",
        })
    }
}

/// Runtime value produced and consumed by [`crate::Program`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Val {
    /// 64-bit signed integer.
    Int(i64),
    /// Boolean.
    Bool(bool),
    /// String tag/identifier.
    Str(String),
}

impl Val {
    /// Static type of this value.
    #[must_use]
    pub const fn ty(&self) -> ValTy {
        match self {
            Self::Int(_) => ValTy::Int,
            Self::Bool(_) => ValTy::Bool,
            Self::Str(_) => ValTy::Str,
        }
    }

    /// Extracts an `i64` if this is [`Val::Int`].
    #[must_use]
    pub const fn as_int(&self) -> Option<i64> {
        match self {
            Self::Int(n) => Some(*n),
            _ => None,
        }
    }

    /// Extracts a `bool` if this is [`Val::Bool`].
    #[must_use]
    pub const fn as_bool(&self) -> Option<bool> {
        match self {
            Self::Bool(b) => Some(*b),
            _ => None,
        }
    }

    /// Extracts a `&str` if this is [`Val::Str`].
    #[must_use]
    pub fn as_str(&self) -> Option<&str> {
        match self {
            Self::Str(s) => Some(s.as_str()),
            _ => None,
        }
    }
}

impl From<i64> for Val {
    fn from(v: i64) -> Self {
        Self::Int(v)
    }
}

impl From<i32> for Val {
    fn from(v: i32) -> Self {
        Self::Int(i64::from(v))
    }
}

impl From<u16> for Val {
    fn from(v: u16) -> Self {
        Self::Int(i64::from(v))
    }
}

impl From<bool> for Val {
    fn from(v: bool) -> Self {
        Self::Bool(v)
    }
}

impl From<&str> for Val {
    fn from(v: &str) -> Self {
        Self::Str(v.to_owned())
    }
}

impl From<String> for Val {
    fn from(v: String) -> Self {
        Self::Str(v)
    }
}

/// Static signature of one host-provided function (for example `rng_draw`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HostFnSig {
    /// Function identifier callable from expressions.
    pub name: String,
    /// Parameter types in positional order.
    pub params: Vec<ValTy>,
    /// Return type.
    pub ret: ValTy,
    /// Evaluation step cost charged every time this host function is called.
    pub step_cost: u32,
}

/// Registry of typed host functions available during compilation and execution.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct HostRegistry {
    fns: Vec<HostFnSig>,
    index: BTreeMap<String, usize>,
}

impl HostRegistry {
    /// Empty registry with no host functions.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Registers a host function and returns its dense index.
    ///
    /// # Panics
    ///
    /// Panics if `name` is not a valid non-keyword identifier, if a function
    /// with the same `name` is already registered, if `name` shadows a
    /// built-in function, or if `step_cost == 0`.
    pub fn register(
        &mut self,
        name: impl Into<String>,
        params: Vec<ValTy>,
        ret: ValTy,
        step_cost: u32,
    ) -> usize {
        let name = name.into();
        assert!(
            is_valid_ident(&name),
            "host function `{name}` is not a valid non-keyword identifier"
        );
        assert!(
            !BUILTIN_NAMES.contains(&name.as_str()),
            "host function `{name}` shadows a built-in function"
        );
        assert!(
            !self.index.contains_key(&name),
            "duplicate host function `{name}`"
        );
        assert!(
            step_cost > 0,
            "host function `{name}` must have step_cost > 0"
        );
        let idx = self.fns.len();
        self.index.insert(name.clone(), idx);
        self.fns.push(HostFnSig {
            name,
            params,
            ret,
            step_cost,
        });
        idx
    }

    /// Looks up a host function by name, returning `(dense_index, signature)`.
    #[must_use]
    pub fn get(&self, name: &str) -> Option<(usize, &HostFnSig)> {
        let &idx = self.index.get(name)?;
        Some((idx, &self.fns[idx]))
    }

    /// Looks up a host function signature by dense index.
    #[must_use]
    pub fn by_index(&self, idx: usize) -> Option<&HostFnSig> {
        self.fns.get(idx)
    }

    /// All registered host function names.
    pub fn names(&self) -> impl Iterator<Item = &str> {
        self.fns.iter().map(|f| f.name.as_str())
    }
}

/// Static input/output contract of a compiled expression.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Signature {
    /// Positional input parameters `(name, type)`.
    pub params: Vec<(String, ValTy)>,
    /// Required expression output type.
    pub ret: ValTy,
}

impl Signature {
    /// Builds a signature with expected return type `ret`.
    #[must_use]
    pub fn new(ret: ValTy) -> Self {
        Self {
            params: Vec::new(),
            ret,
        }
    }

    /// Appends a named input parameter (order matches the slice passed to
    /// [`crate::eval`]).
    ///
    /// # Panics
    ///
    /// Panics if `name` is not a valid non-keyword identifier or is already
    /// declared on this signature.
    #[must_use]
    pub fn param(mut self, name: impl Into<String>, ty: ValTy) -> Self {
        let name = name.into();
        assert!(
            is_valid_ident(&name),
            "parameter `{name}` is not a valid non-keyword identifier"
        );
        assert!(
            !self.params.iter().any(|(n, _)| n == &name),
            "duplicate parameter `{name}`"
        );
        self.params.push((name, ty));
        self
    }

    /// Looks up a parameter by name, returning `(slot_index, type)`.
    #[must_use]
    pub fn find_param(&self, name: &str) -> Option<(usize, ValTy)> {
        self.params
            .iter()
            .enumerate()
            .find_map(|(i, (n, t))| (n == name).then_some((i, *t)))
    }
}
