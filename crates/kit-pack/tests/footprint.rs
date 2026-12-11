//! The mount-time footprint is sound: over generated packs and mods (some
//! ordered, some holding a capability, some re-adding what another added),
//! every conflict the footprint finds before reading the base, identical
//! writes aside, is one composition finds too, whenever composition
//! succeeds, and every error it predicts makes composition fail. So
//! refusing either at mount never refuses a mod set the composed document
//! would accept.

mod common;

use common::*;
use kit_pack::compose::{
    DocWire, ModInput, Provenance, compose, diff_doc, doc_patch_to_wire, load_order,
    parse_doc_patch,
};
use kit_pack::error::{PatchError, PatchErrorKind};
use kit_pack::footprint::record_doc;
use kit_pack::provenance::{Conflict, ConflictKind, Ledger};
use kit_pack::testkit::generate::Gen;
use kit_pack::ty::PackSpec;
use proptest::prelude::*;
use std::collections::BTreeMap;

/// A mod patching document number `pick`: the diff from `base` to a
/// mutation of `from`.
fn mutation(
    spec: &PackSpec,
    from: &kit_pack::compose::Pack,
    base: &kit_pack::compose::Pack,
    g: &mut Gen<'_>,
    pick: usize,
) -> BTreeMap<String, DocWire> {
    let x = mutate_pack(spec, from, g);
    let mut patches = BTreeMap::new();
    let (name, doc) = spec
        .docs
        .iter()
        .nth(pick % spec.docs.len())
        .expect("a document");
    match diff_doc(doc, &base.docs[name], &x.docs[name], g.caps) {
        Ok(Some(p)) => {
            patches.insert(name.clone(), doc_patch_to_wire(doc, &p));
        }
        Ok(None) => {}
        // A mutation of an earlier mod's result can move a merged-directory
        // record to another file, which no patch expresses: no such mod.
        Err(e) if e.kind == PatchErrorKind::HomeMoved => {}
        Err(e) => panic!("diff: {e:?}"),
    }
    patches
}

/// The footprint's conflicts and predicted errors for `mods`, in the load
/// order composition uses.
fn footprint(spec: &PackSpec, mods: &[ModInput]) -> (Vec<Conflict>, Vec<PatchError>) {
    let (order, reach) = load_order(mods).expect("acyclic");
    let mut ledger = Ledger::new(reach);
    let mut errors = Vec::new();
    for (pos, &i) in order.iter().enumerate() {
        let m = &mods[i];
        let held = caps(!m.requires.is_empty());
        for (name, wire) in &m.patches {
            let doc = &spec.docs[name];
            let Ok(parsed) = parse_doc_patch(doc, wire, &held) else {
                continue;
            };
            let pos = u32::try_from(pos).expect("few mods");
            errors.extend(record_doc(doc, name, &parsed, pos, &mut ledger));
        }
    }
    (ledger.conflicts, errors)
}

proptest! {
    #![proptest_config(config(256))]

    #[test]
    fn every_footprint_conflict_is_a_composed_conflict(
        seed: u64,
        floats in prop_oneof![Just(kit_pack::num::FloatPolicy::Disallow), Just(lenient())],
        layout in 0u8..8,
        picks in (0usize..2, 0usize..2, 0usize..2),
    ) {
        let spec = spec(floats);
        let with = caps(true);
        let without = caps(false);
        let mut g = seeded(seed, floats, &without);
        let base = gen_pack(&spec, &mut g);
        let pa = mutation(&spec, &base, &base, &mut g, picks.0);
        let mut gc = seeded(seed ^ 0x9e37_79b9, floats, &with);
        let pb = mutation(&spec, &base, &base, &mut gc, picks.1);
        // `c` sometimes builds on `a`'s result, as an ordered mod would.
        let a_result = compose(&spec, &base, &[ModInput { id: "a".into(), depends: vec![], requires: vec![], patches: pa.clone() }], &without, Provenance::Off);
        let from = match (&a_result, layout & 1) {
            (Ok(c), 1) => c.pack.clone(),
            _ => base.clone(),
        };
        let pc = mutation(&spec, &from, &base, &mut g, picks.2);
        let depends = |bit: u8, on: &str| if layout & bit != 0 { vec![on.to_owned()] } else { vec![] };
        let mods = vec![
            ModInput { id: "a".into(), depends: vec![], requires: vec![], patches: pa },
            ModInput { id: "b".into(), depends: depends(2, "a"), requires: vec![CAP.to_owned()], patches: pb },
            ModInput { id: "c".into(), depends: depends(4, "a"), requires: vec![], patches: pc },
        ];
        let (conflicts, errors) = footprint(&spec, &mods);
        let Ok(composed) = compose(&spec, &base, &mods, &with, Provenance::On) else {
            return Ok(());
        };
        prop_assert!(errors.is_empty(), "{errors:?} predicted, but composition succeeded");
        for c in conflicts {
            if c.kind == ConflictKind::RedundantIdenticalWrite {
                continue;
            }
            prop_assert!(composed.conflicts.contains(&c), "{c:?} not in {:?}", composed.conflicts);
        }
    }
}
