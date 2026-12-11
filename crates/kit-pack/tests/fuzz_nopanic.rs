//! fuzz readiness: the byte and value entrypoints never panic, and
//! neither does composing whatever they accept onto an unrelated base.

mod common;

use common::*;
use kit_pack::compose::{
    DocWire, ModInput, Pack, Provenance, compose, decode_doc, diff_doc, doc_patch_to_wire,
    encode_doc, parse_doc_patch,
};
use kit_pack::constraints::{CheckCx, check};
use kit_pack::fuzz;
use kit_pack::num::FloatPolicy;
use kit_pack::testkit::generate::Rng;
use kit_pack::ty::{Layout, PackSpec};
use proptest::prelude::*;
use serde_json::Value;
use std::collections::BTreeMap;

const VOCAB: &[&str] = &[
    "version",
    "monsters",
    "hp",
    "name",
    "element",
    "rating",
    "aoe",
    "shape",
    "radius_px",
    "width_px",
    "trigger",
    "kind",
    "pct",
    "turns",
    "tags",
    "drops",
    "loot",
    "nickname",
    "formation",
    "ai_script",
    "stats",
    "atk",
    "def",
    "phases",
    "hp_pct",
    "banner",
    "arena",
    "cells",
    "lore",
    "speed",
    "id",
    "index",
    "price",
    "arm",
    "accuracy",
    "hands",
    "kick_power",
    "player_name",
    "face",
    "pick",
    "speaker",
    "lines",
    "portrait",
    "$replace",
    "$unset",
    "$add",
    "$delete",
    "$remove",
    "$x",
    "0",
    "1",
    "5",
    "12",
    "slime",
    "bat",
    "north:1",
    "a:0",
    "00",
    "",
    "Bad",
];
const STRS: &[&str] = &[
    "circle",
    "single",
    "line",
    "fire",
    "rare",
    "on_defeat",
    "after_turns",
    "slime",
    "north:1",
    "",
    "$add",
];
const JSONISH: &[u8] = b"{}[]\":,0123456789-.eE+ $atrunlfse_";

fn leaf() -> impl Strategy<Value = Value> {
    prop_oneof![
        Just(Value::Null),
        any::<bool>().prop_map(Value::Bool),
        (-20i64..300).prop_map(Value::from),
        any::<i64>().prop_map(Value::from),
        any::<u64>().prop_map(Value::from),
        any::<f64>()
            .prop_map(|f| serde_json::Number::from_f64(f).map_or(Value::Null, Value::Number)),
        prop::sample::select(STRS).prop_map(Value::from),
    ]
}

fn value() -> impl Strategy<Value = Value> {
    leaf().prop_recursive(6, 96, 6, |inner| {
        prop_oneof![
            prop::collection::vec(inner.clone(), 0..6).prop_map(Value::Array),
            prop::collection::btree_map(
                prop::sample::select(VOCAB).prop_map(str::to_owned),
                inner,
                0..6
            )
            .prop_map(|m| Value::Object(m.into_iter().collect())),
        ]
    })
}

fn policies() -> [FloatPolicy; 2] {
    [FloatPolicy::Disallow, lenient()]
}

fn one_file(spec: &PackSpec, name: &str, v: Value) -> DocWire {
    match spec.docs[name].layout {
        Layout::File => DocWire::File(v),
        Layout::Dir => DocWire::Dir(BTreeMap::from([("p.json".to_owned(), v)])),
    }
}

/// Composes one mod patching `name` onto `base`, then runs the
/// post-merge checks; returns whether the patch applied.
fn compose_one(spec: &PackSpec, base: &Pack, name: &str, wire: DocWire, with_cap: bool) -> bool {
    let m = ModInput {
        id: "fuzz".into(),
        depends: Vec::new(),
        requires: if with_cap {
            vec![CAP.to_owned()]
        } else {
            Vec::new()
        },
        patches: BTreeMap::from([(name.to_owned(), wire)]),
    };
    let Ok(c) = compose(spec, base, &[m], &caps(true), Provenance::On) else {
        return false;
    };
    let _ = check(&CheckCx {
        spec,
        pack: &c.pack,
        history: &c.history,
        ledger: c.ledger.as_ref(),
        order: &c.order,
    });
    for (n, doc) in &spec.docs {
        let again =
            decode_doc(doc, &encode_doc(doc, &c.pack.docs[n])).expect("composed pack re-decodes");
        assert_eq!(again, c.pack.docs[n], "composed {n} round-trips");
    }
    true
}

proptest! {
    #![proptest_config(config(512))]

    #[test]
    fn arbitrary_bytes_never_panic(data in prop::collection::vec(any::<u8>(), 0..256)) {
        for floats in policies() {
            let spec = spec(floats);
            for doc in spec.docs.values() {
                let _ = fuzz::patch_bytes(doc, &caps(true), &data);
                let _ = fuzz::doc_bytes(doc, &data);
            }
        }
    }

    #[test]
    fn jsonish_bytes_never_panic(data in prop::collection::vec(prop::sample::select(JSONISH), 0..192)) {
        for floats in policies() {
            let spec = spec(floats);
            for doc in spec.docs.values() {
                let _ = fuzz::patch_bytes(doc, &caps(false), &data);
                let _ = fuzz::doc_bytes(doc, &data);
            }
        }
    }

    #[test]
    fn arbitrary_values_never_panic(v in value(), seed in any::<u64>()) {
        for floats in policies() {
            let spec = spec(floats);
            let c = caps(true);
            let base = gen_pack(&spec, &mut seeded(seed, floats, &c));
            for (name, doc) in &spec.docs {
                let wire = one_file(&spec, name, v.clone());
                if let Ok(node) = decode_doc(doc, &wire) {
                    let again = decode_doc(doc, &encode_doc(doc, &node)).expect("re-decodes");
                    prop_assert_eq!(&again, &node);
                }
                if parse_doc_patch(doc, &wire, &c).is_ok() {
                    compose_one(&spec, &base, name, wire, true);
                }
            }
        }
    }
}

/// Mutants of real patches reach deep into parse and apply; each is
/// applied to its own base and to an unrelated one.
#[test]
fn mutated_patches_never_panic() {
    let (mut parsed, mut applied) = (0usize, 0usize);
    for floats in policies() {
        let spec = spec(floats);
        let c = caps(true);
        for seed in 0..400u64 {
            let mut g = seeded(seed, floats, &c);
            let base = gen_pack(&spec, &mut g);
            let x = mutate_pack(&spec, &base, &mut g);
            let other = gen_pack(&spec, &mut seeded(seed ^ 0x5eed, floats, &c));
            let mut rng = Rng::new(seed.wrapping_add(7));
            for (name, doc) in &spec.docs {
                let Some(p) = diff_doc(doc, &base.docs[name], &x.docs[name], &c).expect("diff")
                else {
                    continue;
                };
                let wire = doc_patch_to_wire(doc, &p);
                let values: Vec<Value> = match wire {
                    DocWire::File(v) => vec![v],
                    DocWire::Dir(fs) => fs.into_values().collect(),
                };
                for v in values {
                    for _ in 0..8 {
                        let mut m = v.clone();
                        for _ in 0..=rng.below(3) {
                            mutate_json(&mut m, &mut rng, 0);
                        }
                        let w = one_file(&spec, name, m);
                        if parse_doc_patch(doc, &w, &c).is_err() {
                            continue;
                        }
                        parsed += 1;
                        for b in [&base, &other] {
                            if compose_one(&spec, b, name, w.clone(), seed % 3 != 0) {
                                applied += 1;
                            }
                        }
                    }
                }
            }
        }
    }
    println!("mutants parsed {parsed}, compositions applied {applied}");
    assert!(
        parsed > 2000 && applied > 1000,
        "mutation fuzzing is not vacuous"
    );
}
