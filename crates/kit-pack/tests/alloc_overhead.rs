//! Provenance costs nothing per untouched base field: the same mod stack
//! composed onto 1k, 10k and 100k-record bases costs exactly the same extra
//! allocations and bytes when the ledger is on. Counts only, no timing.

use allocation_counter::{AllocationInfo, measure};
use kit_pack::compose::{ModInput, Pack};
use kit_pack::testkit::workload::{self, Run};
use kit_pack::ty::PackSpec;

struct Sample {
    run: Run,
    allocs: u64,
    bytes: u64,
}

fn sample(
    spec: &PackSpec,
    base: &Pack,
    mods: &[ModInput],
    order: &(Vec<usize>, Vec<Vec<bool>>),
    provenance: bool,
) -> Sample {
    // The clone happens outside the measurement: only composition counts.
    let mut pack = base.clone();
    let mut run = None;
    let AllocationInfo {
        count_total,
        bytes_total,
        ..
    } = measure(|| run = Some(workload::apply(spec, &mut pack, mods, order, provenance)));
    Sample {
        run: run.expect("measured closure ran"),
        allocs: count_total,
        bytes: bytes_total,
    }
}

#[test]
fn provenance_overhead_is_independent_of_base_size() {
    let spec = workload::spec();
    let mods = workload::mods();
    let order = workload::order(&mods);
    let mut overheads = Vec::new();
    for records in [1_000, 10_000, 100_000] {
        let base = workload::base(&spec, records);
        let off = sample(&spec, &base, &mods, &order, false);
        let on = sample(&spec, &base, &mods, &order, true);
        println!(
            "{records} records: off {} allocs / {} B, on {} allocs / {} B, \
             overhead {} allocs / {} B, {} ledger paths, {} conflicts",
            off.allocs,
            off.bytes,
            on.allocs,
            on.bytes,
            on.allocs - off.allocs,
            on.bytes - off.bytes,
            on.run.ledger_paths,
            on.run.conflicts,
        );
        assert_eq!(off.run.ledger_paths, 0);
        assert!(
            on.run.conflicts > 0 && on.run.ledger_paths > 0,
            "the workload exercises the ledger"
        );
        assert!(on.allocs > off.allocs, "the ledger allocates something");
        overheads.push((
            on.allocs - off.allocs,
            on.bytes - off.bytes,
            on.run.ledger_paths,
            on.run.conflicts,
        ));
    }
    assert!(
        overheads.windows(2).all(|w| w[0] == w[1]),
        "overhead (allocs, bytes, paths, conflicts) by size: {overheads:?}"
    );
}
