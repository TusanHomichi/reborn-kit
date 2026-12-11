//! Number policy: integer strictness and float canonicalization, chosen per
//! document so integer-only tables and float-bearing tables share one engine.

use crate::error::{Expected, PatchErrorKind};
use serde_json::Value;

/// Largest integer magnitude a spec may declare: every bound and every
/// in-range value is then exact as an `f64`, so integer checks agree with
/// JSON Schema validators that compare numerically.
pub const SAFE_INT: i64 = (1 << 53) - 1;

/// Storage width floats are canonicalized to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FloatWidth {
    /// Round through `f32` and keep its shortest decimal spelling.
    F32,
    /// Keep the parsed `f64`.
    F64,
}

/// How a document treats floats.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FloatPolicy {
    /// No float fields; integer positions reject integral floats such as
    /// `1.0` and `1e2`, as typed integer loaders do.
    Disallow,
    /// Float fields allowed and canonicalized to `width`; integer positions
    /// accept integral floats and store them as integers.
    Allow {
        /// Float storage width.
        width: FloatWidth,
    },
}

impl FloatPolicy {
    /// Whether float fields are allowed.
    #[must_use]
    pub fn allows_floats(self) -> bool {
        matches!(self, Self::Allow { .. })
    }
}

/// Reads an integer in `min..=max` under `policy`.
///
/// Range is checked before integral-float strictness, so the strict-only
/// rejection ([`PatchErrorKind::IntegralFloat`]) fires only where a JSON Schema
/// `integer` with the same bounds would accept.
///
/// # Errors
///
/// Wrong type, fractional value, out of range, or a strict integral float.
pub fn read_int(v: &Value, min: i64, max: i64, policy: FloatPolicy) -> Result<i64, PatchErrorKind> {
    let Value::Number(n) = v else {
        return Err(PatchErrorKind::WrongType(Expected::Integer));
    };
    if let Some(i) = n.as_i64() {
        return if (min..=max).contains(&i) {
            Ok(i)
        } else {
            Err(PatchErrorKind::OutOfRange)
        };
    }
    if n.as_u64().is_some() {
        return Err(PatchErrorKind::OutOfRange);
    }
    let f = n.as_f64().unwrap_or(f64::NAN);
    if !f.is_finite() || f.fract() != 0.0 {
        return Err(PatchErrorKind::NotAnInteger);
    }
    #[allow(clippy::cast_precision_loss)]
    if f < min as f64 || f > max as f64 {
        return Err(PatchErrorKind::OutOfRange);
    }
    match policy {
        FloatPolicy::Disallow => Err(PatchErrorKind::IntegralFloat),
        #[allow(clippy::cast_possible_truncation)]
        FloatPolicy::Allow { .. } => Ok(f as i64),
    }
}

/// Reads a float in `min..=max` (checked on the raw value) and canonicalizes it.
///
/// # Errors
///
/// Wrong type or out of range.
pub fn read_float(v: &Value, min: f64, max: f64, width: FloatWidth) -> Result<f64, PatchErrorKind> {
    let Value::Number(n) = v else {
        return Err(PatchErrorKind::WrongType(Expected::Number));
    };
    let f = n.as_f64().unwrap_or(f64::NAN);
    if !(min..=max).contains(&f) {
        return Err(PatchErrorKind::OutOfRange);
    }
    Ok(canon_float(f, width))
}

/// Canonical form of a float: rounded to `width`, spelled by its shortest
/// round-trip decimal, with `-0.0` folded into `0.0`. Idempotent.
#[must_use]
pub fn canon_float(f: f64, width: FloatWidth) -> f64 {
    let c = match width {
        FloatWidth::F64 => f,
        #[allow(clippy::cast_possible_truncation)]
        FloatWidth::F32 => {
            let narrow = f as f32;
            narrow.to_string().parse::<f64>().unwrap_or(f)
        }
    };
    if c == 0.0 { 0.0 } else { c }
}

/// JSON number for a canonical float.
#[must_use]
pub fn float_value(f: f64) -> Value {
    Value::from(f)
}
