// Every variant of `ConflictKind`, matched without a wildcard: compiled inside
// the crate (so a new variant must be listed here) and, from outside,
// the doctest proving `ConflictKind` is `#[non_exhaustive]`.
fn every_conflict_kind(kind: &kit_pack::provenance::ConflictKind) -> &'static str {
    use kit_pack::provenance::ConflictKind as K;
    match kind {
        K::UnorderedFieldConflict => "UnorderedFieldConflict",
        K::IntentionalOverride => "IntentionalOverride",
        K::RedundantIdenticalWrite => "RedundantIdenticalWrite",
        K::RedundantDelete => "RedundantDelete",
        K::DeleteVsEditHazard => "DeleteVsEditHazard",
    }
}
