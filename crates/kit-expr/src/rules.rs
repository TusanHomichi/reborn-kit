//! Ordered conditional rule tables (for AI policies, play calling, encounter
//! weights, and priority-ordered overrides).

use crate::compiler::{CompileLimits, Program, compile};
use crate::error::{CompileError, EvalError};
use crate::ty::{HostRegistry, Signature, Val, ValTy};
use crate::vm::{EvalBudget, HostEnv, eval_with_host_steps};
use serde::{Deserialize, Serialize};

/// Data wire representation of one rule in an ordered decision table.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RuleEntry {
    /// Optional rule identifier for diagnostics and tracing.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub id: Option<String>,
    /// Higher priority evaluates earlier; equal priority keeps declaration order.
    #[serde(default)]
    pub priority: i32,
    /// Boolean predicate expression; when omitted, always matches (`true`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub when: Option<String>,
    /// Result expression evaluated when `when` matches.
    pub value: String,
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
    rules: Vec<CompiledRule>,
}

/// Failure compiling one entry in a [`RuleEntry`] slice.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RuleCompileError {
    /// Index in the caller's input `entries` slice.
    pub index: usize,
    /// Optional rule id.
    pub id: Option<String>,
    /// Which field failed (`"when"` or `"value"`).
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
    /// Compiles `entries` against `value_signature` (the `when` predicate uses
    /// the same parameters with return type [`ValTy::Bool`]), sorting stably by
    /// descending `priority`.
    ///
    /// # Errors
    ///
    /// Returns every rule compilation error found (never stopping at the first).
    pub fn compile(
        entries: &[RuleEntry],
        value_signature: &Signature,
        hosts: &HostRegistry,
        limits: &CompileLimits,
    ) -> Result<Self, Vec<RuleCompileError>> {
        let cond_sig = Signature {
            params: value_signature.params.clone(),
            ret: ValTy::Bool,
        };
        let mut compiled = Vec::with_capacity(entries.len());
        let mut errors = Vec::new();

        for (index, entry) in entries.iter().enumerate() {
            let when = match &entry.when {
                Some(src) => match compile(src, &cond_sig, hosts, limits) {
                    Ok(prog) => Some(prog),
                    Err(error) => {
                        errors.push(RuleCompileError {
                            index,
                            id: entry.id.clone(),
                            field: "when",
                            error,
                        });
                        continue;
                    }
                },
                None => None,
            };
            let value = match compile(&entry.value, value_signature, hosts, limits) {
                Ok(prog) => prog,
                Err(error) => {
                    errors.push(RuleCompileError {
                        index,
                        id: entry.id.clone(),
                        field: "value",
                        error,
                    });
                    continue;
                }
            };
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
    /// A single shared `budget.max_steps` counter bounds total steps across all
    /// evaluated predicates and the winning rule's value expression.
    ///
    /// # Errors
    ///
    /// Any [`EvalError`] from evaluating a predicate or the winning rule's value.
    pub fn eval_first(
        &self,
        inputs: &[Val],
        host: &mut dyn HostEnv,
        budget: EvalBudget,
    ) -> Result<Option<(Option<&str>, Val)>, EvalError> {
        let mut steps = 0u32;
        for rule in &self.rules {
            let matched = match &rule.when {
                Some(cond) => eval_with_host_steps(cond, inputs, host, budget, &mut steps)?
                    .as_bool()
                    .expect("typechecked bool"),
                None => true,
            };
            if matched {
                let value = eval_with_host_steps(&rule.value, inputs, host, budget, &mut steps)?;
                return Ok(Some((rule.id.as_deref(), value)));
            }
        }
        Ok(None)
    }
}
