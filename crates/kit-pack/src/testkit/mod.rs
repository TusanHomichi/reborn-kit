//! Test tooling, behind the `testkit` feature: deterministic value and
//! mutation generators, spec inference for packs whose types a test does not
//! link, and the provenance workload the allocation test and benchmarks
//! share. Nothing here is part of the runtime contract.

pub mod generate;
pub mod infer;
pub mod workload;
