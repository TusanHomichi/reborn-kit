// Every variant of `ComposeError`, matched without a wildcard: compiled inside
// the crate (so a new variant must be listed here) and, from outside,
// the doctest proving `ComposeError` is `#[non_exhaustive]`.
fn every_compose_error(kind: &kit_pack::compose::ComposeError) -> &'static str {
    use kit_pack::compose::ComposeError as K;
    match kind {
        K::DuplicateModId(..) => "DuplicateModId",
        K::MissingDependency { .. } => "MissingDependency",
        K::DependencyCycle(..) => "DependencyCycle",
        K::MissingHostCapability { .. } => "MissingHostCapability",
        K::UnknownDoc { .. } => "UnknownDoc",
        K::Patch { .. } => "Patch",
    }
}
