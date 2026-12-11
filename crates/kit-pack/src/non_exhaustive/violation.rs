// Every variant of `Violation`, matched without a wildcard: compiled inside
// the crate (so a new variant must be listed here) and, from outside,
// the doctest proving `Violation` is `#[non_exhaustive]`.
fn every_violation(kind: &kit_pack::constraints::Violation) -> &'static str {
    use kit_pack::constraints::Violation as K;
    match kind {
        K::DanglingRef { .. } => "DanglingRef",
        K::BudgetExceeded { .. } => "BudgetExceeded",
        K::RowCount { .. } => "RowCount",
        K::Rule { .. } => "Rule",
    }
}
