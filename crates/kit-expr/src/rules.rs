//! Ordered conditional rule tables (for AI policies, play calling, encounter
//! weights, and priority-ordered overrides).

use crate::compiler::{CompileLimits, Program, compile};
use crate::error::{CompileError, CompileErrorKind, EvalError};
use crate::ty::{HostRegistry, Signature, Val, ValTy};
use crate::vm::{EvalBudget, HostEnv, eval_with_host_validated, validate_inputs};
use kit_diag::Span;
use serde::{Deserialize, Deserializer, Serialize};

/// Rejects explicit `null` when a field is present while still allowing the
/// field to be omitted via `#[serde(default)]`.
fn deserialize_some_string<'de, D>(de: D) -> Result<Option<String>, D::Error>
where
    D: Deserializer<'de>,
{
    String::deserialize(de).map(Some)
}

/// Data wire representation of one rule in an ordered decision table.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RuleEntry {
    /// Optional rule identifier for diagnostics and tracing.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "deserialize_some_string"
    )]
    pub id: Option<String>,
    /// Higher priority evaluates earlier; equal priority keeps declaration order.
    #[serde(default)]
    pub priority: i32,
    /// Boolean predicate expression; when omitted, always matches (`true`).
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "deserialize_some_string"
    )]
    pub when: Option<String>,
    /// Result expression evaluated when `when` matches.
    pub value: String,
}

/// Aggregate mount-time limits bounding a [`CompiledRuleTable`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RuleTableLimits {
    /// Maximum number of rule entries in a single table.
    pub max_rules: usize,
    /// Maximum total compiled bytecode instructions retained across all rules.
    pub max_total_instructions: usize,
    /// Maximum total constant string bytes retained across all rules.
    pub max_total_string_bytes: usize,
    /// Maximum total lookup-table points retained across all rules.
    pub max_total_table_points: usize,
    /// Per-expression compilation limits.
    pub expr: CompileLimits,
}

impl Default for RuleTableLimits {
    fn default() -> Self {
        Self {
            max_rules: 256,
            max_total_instructions: 16_384,
            max_total_string_bytes: 64 * 1024,
            max_total_table_points: 2_048,
            expr: CompileLimits::default(),
        }
    }
}

/// One compiled entry inside a [`CompiledRuleTable`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CompiledRule {
    /// Optional rule identifier.
    pub id: Option<String>,
    /// Rule priority.
    pub priority: i32,
    /// Compiled predicate (`None` means unconditionally true).
    pub when: Option<Program>,
    /// Compiled result expression.
    pub value: Program,
}

/// Ordered table of compiled condition -> result rules.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CompiledRuleTable {
    signature: Signature,
    rules: Vec<CompiledRule>,
}

/// Failure compiling one entry (or enforcing table-wide bounds) in a
/// [`RuleEntry`] slice.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RuleCompileError {
    /// Index in the caller's input `entries` slice (`0` for table-level limits).
    pub index: usize,
    /// Optional rule id.
    pub id: Option<String>,
    /// Which field failed (`"when"`, `"value"`, or `"table"`).
    pub field: &'static str,
    /// Located expression compilation error.
    pub error: CompileError,
}

impl std::fmt::Display for RuleCompileError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match &self.id {
            Some(id) => write!(
                f,
                "rule #{index} (`{id}`) `{field}`: {err}",
                index = self.index,
                field = self.field,
                err = self.error
            ),
            None => write!(
                f,
                "rule #{index} `{field}`: {err}",
                index = self.index,
                field = self.field,
                err = self.error
            ),
        }
    }
}

impl std::error::Error for RuleCompileError {}

impl CompiledRuleTable {
    /// Compiles `entries` against `value_signature` using default aggregate
    /// table limits paired with per-expression `limits`.
    ///
    /// # Errors
    ///
    /// Returns every rule compilation error found (never stopping at the first
    /// invalid field within a rule).
    pub fn compile(
        entries: &[RuleEntry],
        value_signature: &Signature,
        hosts: &HostRegistry,
        limits: &CompileLimits,
    ) -> Result<Self, Vec<RuleCompileError>> {
        let table_limits = RuleTableLimits {
            expr: *limits,
            ..RuleTableLimits::default()
        };
        Self::compile_with_limits(entries, value_signature, hosts, &table_limits)
    }

    /// Compiles `entries` against `value_signature` under explicit aggregate
    /// [`RuleTableLimits`], sorting stably by descending `priority`.
    ///
    /// # Errors
    ///
    /// Returns table-wide limit violations or every per-entry compilation error
    /// found across both `when` and `value`.
    pub fn compile_with_limits(
        entries: &[RuleEntry],
        value_signature: &Signature,
        hosts: &HostRegistry,
        limits: &RuleTableLimits,
    ) -> Result<Self, Vec<RuleCompileError>> {
        if entries.len() > limits.max_rules {
            return Err(vec![RuleCompileError {
                index: 0,
                id: None,
                field: "table",
                error: CompileError::new(
                    Span { start: 0, end: 0 },
                    CompileErrorKind::LimitExceeded {
                        limit: "rule table entry count",
                        found: entries.len(),
                        max: limits.max_rules,
                    },
                ),
            }]);
        }

        let cond_sig = Signature {
            params: value_signature.params.clone(),
            ret: ValTy::Bool,
        };
        let mut compiled = Vec::with_capacity(entries.len());
        let mut errors = Vec::new();
        let mut total_instructions = 0usize;
        let mut total_string_bytes = 0usize;
        let mut total_table_points = 0usize;

        for (index, entry) in entries.iter().enumerate() {
            let mut rule_ok = true;
            let when = match &entry.when {
                Some(src) => match compile(src, &cond_sig, hosts, &limits.expr) {
                    Ok(prog) => Some(prog),
                    Err(error) => {
                        rule_ok = false;
                        errors.push(RuleCompileError {
                            index,
                            id: entry.id.clone(),
                            field: "when",
                            error,
                        });
                        None
                    }
                },
                None => None,
            };
            let value = match compile(&entry.value, value_signature, hosts, &limits.expr) {
                Ok(prog) => Some(prog),
                Err(error) => {
                    rule_ok = false;
                    errors.push(RuleCompileError {
                        index,
                        id: entry.id.clone(),
                        field: "value",
                        error,
                    });
                    None
                }
            };
            if !rule_ok {
                continue;
            }
            let value = value.expect("value compiled");

            let add_instrs =
                when.as_ref().map_or(0, Program::instruction_count) + value.instruction_count();
            let add_str_bytes =
                when.as_ref().map_or(0, Program::string_bytes) + value.string_bytes();
            let add_table_pts =
                when.as_ref().map_or(0, Program::table_point_count) + value.table_point_count();

            total_instructions = total_instructions.saturating_add(add_instrs);
            if total_instructions > limits.max_total_instructions {
                errors.push(RuleCompileError {
                    index,
                    id: entry.id.clone(),
                    field: "table",
                    error: CompileError::new(
                        Span { start: 0, end: 0 },
                        CompileErrorKind::LimitExceeded {
                            limit: "rule table total instruction count",
                            found: total_instructions,
                            max: limits.max_total_instructions,
                        },
                    ),
                });
                break;
            }
            total_string_bytes = total_string_bytes.saturating_add(add_str_bytes);
            if total_string_bytes > limits.max_total_string_bytes {
                errors.push(RuleCompileError {
                    index,
                    id: entry.id.clone(),
                    field: "table",
                    error: CompileError::new(
                        Span { start: 0, end: 0 },
                        CompileErrorKind::LimitExceeded {
                            limit: "rule table total string bytes",
                            found: total_string_bytes,
                            max: limits.max_total_string_bytes,
                        },
                    ),
                });
                break;
            }
            total_table_points = total_table_points.saturating_add(add_table_pts);
            if total_table_points > limits.max_total_table_points {
                errors.push(RuleCompileError {
                    index,
                    id: entry.id.clone(),
                    field: "table",
                    error: CompileError::new(
                        Span { start: 0, end: 0 },
                        CompileErrorKind::LimitExceeded {
                            limit: "rule table total lookup-table points",
                            found: total_table_points,
                            max: limits.max_total_table_points,
                        },
                    ),
                });
                break;
            }

            compiled.push((
                index,
                CompiledRule {
                    id: entry.id.clone(),
                    priority: entry.priority,
                    when,
                    value,
                },
            ));
        }

        if !errors.is_empty() {
            return Err(errors);
        }

        // Stable descending priority order; ties keep declaration order.
        compiled.sort_by(|(idx_a, a), (idx_b, b)| {
            b.priority.cmp(&a.priority).then_with(|| idx_a.cmp(idx_b))
        });

        Ok(Self {
            signature: value_signature.clone(),
            rules: compiled.into_iter().map(|(_, r)| r).collect(),
        })
    }

    /// Compiled rules in evaluation order (highest priority first).
    #[must_use]
    pub fn rules(&self) -> &[CompiledRule] {
        &self.rules
    }

    /// Evaluates rules in priority order and returns `(matched_rule_id, value)`
    /// for the **first** rule whose `when` predicate evaluates to `true`, or
    /// `Ok(None)` if no rule matches.
    ///
    /// Inputs are validated once up front (without cloning string values), and
    /// a single shared `budget.max_steps` counter bounds total steps across all
    /// evaluated predicates and the winning rule's value expression.
    ///
    /// # Errors
    ///
    /// Any [`EvalError`] from input validation, evaluating a predicate, or
    /// evaluating the winning rule's value.
    pub fn eval_first(
        &self,
        inputs: &[Val],
        host: &mut dyn HostEnv,
        budget: EvalBudget,
    ) -> Result<Option<(Option<&str>, Val)>, EvalError> {
        validate_inputs(&self.signature.params, inputs, budget)?;
        let mut steps = 0u32;
        for rule in &self.rules {
            let matched = match &rule.when {
                Some(cond) => eval_with_host_validated(cond, inputs, host, budget, &mut steps)?
                    .as_bool()
                    .expect("typechecked bool"),
                None => true,
            };
            if matched {
                let value =
                    eval_with_host_validated(&rule.value, inputs, host, budget, &mut steps)?;
                return Ok(Some((rule.id.as_deref(), value)));
            }
        }
        Ok(None)
    }
}
