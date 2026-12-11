//! algebraic laws, checked with `proptest` over generated packs and
//! spec-legal mutations under both number policies and both capability sets.

mod common;

use common::*;
use kit_pack::apply::{ApplyCx, History};
use kit_pack::compose::{
    DocWire, ModInput, Provenance, apply_doc, compose, decode_doc, diff_doc, doc_patch_to_wire,
    parse_doc_patch,
};
use kit_pack::error::SegRef;
use kit_pack::key::{AtomTy, Key, KeyTy};
use kit_pack::num::{FloatPolicy, FloatWidth, canon_float};
use kit_pack::provenance::{ConflictKind, Off};
use kit_pack::ty::PackSpec;
use kit_pack::wire::{Cx, Mode, decode, encode};
use proptest::prelude::*;
use serde_json::Value;
use std::collections::BTreeMap;

fn policies() -> impl Strategy<Value = FloatPolicy> {
    prop_oneof![Just(FloatPolicy::Disallow), Just(lenient())]
}

/// `diff`, then wire, then parse, then apply: returns the patched document.
fn roundtrip_doc(
    spec: &PackSpec,
    name: &str,
    base: &kit_pack::node::Node,
    x: &kit_pack::node::Node,
    with_cap: bool,
) -> kit_pack::node::Node {
    let doc = &spec.docs[name];
    let caps = caps(with_cap);
    let patch = diff_doc(doc, base, x, &caps).unwrap_or_else(|e| panic!("diff {name}: {e}"));
    let Some(patch) = patch else {
        assert_eq!(base, x, "{name}: no patch for different values");
        return base.clone();
    };
    let wire = doc_patch_to_wire(doc, &patch);
    let parsed = parse_doc_patch(doc, &wire, &caps)
        .unwrap_or_else(|e| panic!("parse {name}: {e}\n{wire:?}"));
    assert_eq!(parsed, patch, "{name}: patch AST survives its wire form");
    let mut out = base.clone();
    let mut history = History::default();
    let mut conflicts = Vec::new();
    let mut cx = ApplyCx {
        mod_ix: 0,
        caps: &caps,
        home: None,
        history: &mut history,
        rec: &mut Off,
        conflicts: &mut conflicts,
        path: vec![SegRef::Doc(name)],
    };
    apply_doc(doc, &mut out, &parsed, &mut cx)
        .unwrap_or_else(|e| panic!("apply {name}: {e}\n{wire:?}"));
    out
}

proptest! {
    #![proptest_config(config(384))]

    /// Codec round trip: `decode(encode(n)) == n` for every generated value,
    /// and `encode` is a fixed point on canonical wire.
    #[test]
    fn codec_roundtrip(seed: u64, floats in policies()) {
        let spec = spec(floats);
        let c = caps(false);
        let pack = gen_pack(&spec, &mut seeded(seed, floats, &c));
        let w = wire(&spec, &pack);
        let back = decode_all(&spec, &w);
        prop_assert_eq!(&back, &pack);
        prop_assert_eq!(wire(&spec, &back), w);
    }

    /// `apply(base, diff(base, x)) == x`, through the canonical wire form.
    #[test]
    fn apply_diff_is_identity_on_x(seed: u64, floats in policies(), with_cap: bool) {
        let spec = spec(floats);
        let c = caps(with_cap);
        let mut g = seeded(seed, floats, &c);
        let base = gen_pack(&spec, &mut g);
        let x = mutate_pack(&spec, &base, &mut g);
        for name in spec.docs.keys() {
            let out = roundtrip_doc(&spec, name, &base.docs[name], &x.docs[name], with_cap);
            prop_assert_eq!(&out, &x.docs[name], "doc {}", name);
        }
    }

    /// Identity: `diff(x, x)` is empty, and an empty patch changes nothing.
    #[test]
    fn identity_patch(seed: u64, floats in policies()) {
        let spec = spec(floats);
        let c = caps(false);
        let pack = gen_pack(&spec, &mut seeded(seed, floats, &c));
        for (name, doc) in &spec.docs {
            let n = &pack.docs[name];
            prop_assert!(diff_doc(doc, n, n, &c).expect("diff").is_none());
            let empty = match doc.layout {
                kit_pack::ty::Layout::File => DocWire::File(serde_json::json!({})),
                kit_pack::ty::Layout::Dir => DocWire::Dir(BTreeMap::from([("z.json".to_owned(), serde_json::json!({}))])),
            };
            let m = ModInput { id: "noop".into(), depends: vec![], requires: vec![], patches: BTreeMap::from([(name.clone(), empty)]) };
            let out = compose(&spec, &pack, &[m], &c, Provenance::On).expect("empty patch composes");
            prop_assert_eq!(&out.pack.docs[name], n);
            prop_assert!(out.conflicts.is_empty());
        }
    }

    /// Determinism: composition depends only on the mod set, not on the order
    /// the list was given in, nor on the run.
    #[test]
    fn composition_is_deterministic(seed: u64, floats in policies(), rot in 0usize..3) {
        let spec = spec(floats);
        let c = caps(false);
        let mut g = seeded(seed, floats, &c);
        let base = gen_pack(&spec, &mut g);
        let mods: Vec<ModInput> = (0..3).map(|i| mod_from_mutation(&spec, &base, &mut g, &format!("m{i}"))).collect();
        let mut rotated = mods.clone();
        rotated.rotate_left(rot);
        let a = compose(&spec, &base, &mods, &c, Provenance::On);
        let b = compose(&spec, &base, &rotated, &c, Provenance::On);
        let again = compose(&spec, &base, &mods, &c, Provenance::On);
        match (a, b, again) {
            (Ok(a), Ok(b), Ok(again)) => {
                prop_assert_eq!(&a.pack, &b.pack);
                prop_assert_eq!(&a.conflicts, &b.conflicts);
                prop_assert_eq!(&a.pack, &again.pack);
            }
            (Err(a), Err(b), Err(again)) => {
                prop_assert_eq!(&a, &b);
                prop_assert_eq!(&a, &again);
            }
            _ => prop_assert!(false, "outcome depends on list order"),
        }
    }

    /// Commute or conflict: for two unrelated mods, if the two load orders
    /// disagree, the classifier reports an order-dependent conflict.
    #[test]
    fn commute_or_conflict(seed: u64, floats in policies()) {
        let spec = spec(floats);
        let c = caps(false);
        let mut g = seeded(seed, floats, &c);
        let base = gen_pack(&spec, &mut g);
        let pa = mod_from_mutation(&spec, &base, &mut g, "a").patches;
        let pb = mod_from_mutation(&spec, &base, &mut g, "b").patches;
        let named = |id: &str, patches: &BTreeMap<String, DocWire>| ModInput { id: id.into(), depends: vec![], requires: vec![], patches: patches.clone() };
        let ab = compose(&spec, &base, &[named("a", &pa), named("b", &pb)], &c, Provenance::On);
        let ba = compose(&spec, &base, &[named("a", &pb), named("b", &pa)], &c, Provenance::On);
        let order_dependent = |r: &kit_pack::compose::Composed| r.conflicts.iter().any(|k| matches!(k.kind, ConflictKind::UnorderedFieldConflict | ConflictKind::DeleteVsEditHazard));
        match (&ab, &ba) {
            (Ok(x), Ok(y)) if x.pack != y.pack => prop_assert!(order_dependent(x) && order_dependent(y)),
            (Ok(x), Err(_)) => prop_assert!(order_dependent(x)),
            (Err(_), Ok(y)) => prop_assert!(order_dependent(y)),
            _ => {}
        }
    }

    /// Union variant safety: whatever a generated patch does, every union in
    /// the result decodes cleanly under its own variant (no field bleed).
    #[test]
    fn unions_never_bleed(seed: u64, floats in policies()) {
        let spec = spec(floats);
        let c = caps(false);
        let mut g = seeded(seed, floats, &c);
        let base = gen_pack(&spec, &mut g);
        let m = mod_from_mutation(&spec, &base, &mut g, "m");
        if let Ok(out) = compose(&spec, &base, &[m], &c, Provenance::Off) {
            let w = wire(&spec, &out.pack);
            for (name, d) in &w {
                prop_assert!(decode_doc(&spec.docs[name], d).is_ok(), "doc {} decodes", name);
            }
        }
    }

    /// Float canonicalization is idempotent and survives the codec.
    #[test]
    fn float_canon_idempotent(x in proptest::num::f64::NORMAL | proptest::num::f64::SUBNORMAL | proptest::num::f64::ZERO) {
        for width in [FloatWidth::F32, FloatWidth::F64] {
            let once = canon_float(x, width);
            prop_assert_eq!(canon_float(once, width).to_bits(), once.to_bits());
            if once.is_finite() {
                let ty = kit_pack::ty::Ty::Float { min: -f64::MAX, max: f64::MAX };
                let cx = Cx { floats: FloatPolicy::Allow { width }, mode: Mode::Base };
                let n = decode(&ty, &Value::from(x), &cx).expect("finite floats decode");
                let text = serde_json::to_string(&encode(&ty, &n)).expect("serialize");
                let reread: Value = serde_json::from_str(&text).expect("reparse");
                prop_assert_eq!(decode(&ty, &reread, &cx).expect("redecode"), n);
            }
        }
    }

    /// Keys: one spelling per key, in both positions.
    #[test]
    fn key_spellings_roundtrip(name in "[a-z0-9_.:]{0,12}|[0-9]{1,4}(:[a-z_][a-z0-9_.]{0,5})?") {
        let grammars = [
            KeyTy::int(4),
            KeyTy::str(8),
            KeyTy(vec![AtomTy::Int { digits: 4 }, AtomTy::Str { max_len: 6 }]),
        ];
        for kt in &grammars {
            if let Ok(k) = kt.parse_name(&name) {
                prop_assert_eq!(k.name(), name.clone(), "canonical spelling");
                prop_assert_eq!(kt.parse_value(&k.to_json(), FloatPolicy::Disallow).ok(), Some(k.clone()));
                prop_assert!(kt.admits(&k));
            }
        }
    }

    /// Set operations commute or conflict: two unrelated mods touching
    /// different elements of one set give the same outcome in either load
    /// order with no hazard; otherwise any order dependence (a different
    /// set, or one order failing) is reported as an order hazard.
    #[test]
    fn set_ops_commute_or_conflict(a in proptest::collection::vec(0u8..3, 3), b in proptest::collection::vec(0u8..3, 3)) {
        const ELEMS: [&str; 3] = ["rare", "cursed", "quest"];
        let ops = |choice: &[u8]| {
            let pick = |op: u8| ELEMS.iter().zip(choice).filter(|(_, c)| **c == op).map(|(e, _)| *e).collect::<Vec<_>>();
            let (add, remove) = (pick(1), pick(2));
            let mut set = serde_json::Map::new();
            if !add.is_empty() { set.insert("$add".into(), add.into()); }
            if !remove.is_empty() { set.insert("$remove".into(), remove.into()); }
            serde_json::json!({"7": {"tags": set}})
        };
        prop_assume!(a.iter().any(|c| *c != 0) && b.iter().any(|c| *c != 0));
        let spec = spec(lenient());
        let base = pack_of(&spec, vec![("items", items_base())]);
        let (pa, pb) = (ops(&a), ops(&b));
        let ab = run(&spec, &base, &[file_mod("a", &[], vec![("items", pa.clone())]), file_mod("b", &[], vec![("items", pb.clone())])]);
        let ba = run(&spec, &base, &[file_mod("a", &[], vec![("items", pb)]), file_mod("b", &[], vec![("items", pa)])]);
        let hazard = |r: &kit_pack::compose::Composed| r.conflicts.iter().any(|k| k.kind == ConflictKind::UnorderedFieldConflict);
        let disjoint = a.iter().zip(&b).all(|(x, y)| *x == 0 || *y == 0);
        if disjoint {
            match (&ab, &ba) {
                (Ok(x), Ok(y)) => {
                    prop_assert_eq!(&x.pack, &y.pack);
                    prop_assert!(!hazard(x) && !hazard(y));
                }
                (Err(x), Err(y)) => prop_assert_eq!(kind_of(Err(x.clone())), kind_of(Err(y.clone()))),
                _ => prop_assert!(false, "disjoint set edits succeed or fail alike in both orders"),
            }
        }
        match (&ab, &ba) {
            (Ok(x), Ok(y)) if x.pack != y.pack => prop_assert!(hazard(x) && hazard(y)),
            (Ok(x), Err(_)) => prop_assert!(hazard(x)),
            (Err(_), Ok(y)) => prop_assert!(hazard(y)),
            _ => {}
        }
    }
}

/// A mod whose patches are the diff to an independent mutation of `base`.
pub fn mod_from_mutation(
    spec: &PackSpec,
    base: &kit_pack::compose::Pack,
    g: &mut kit_pack::testkit::generate::Gen<'_>,
    id: &str,
) -> ModInput {
    let x = mutate_pack(spec, base, g);
    let mut patches = BTreeMap::new();
    for (name, doc) in &spec.docs {
        if let Some(p) = diff_doc(doc, &base.docs[name], &x.docs[name], g.caps).expect("diff") {
            patches.insert(name.clone(), doc_patch_to_wire(doc, &p));
        }
    }
    ModInput {
        id: id.to_owned(),
        depends: vec![],
        requires: vec![],
        patches,
    }
}

#[test]
fn key_atoms_reject_noncanonical_spellings() {
    let kt = KeyTy::int(4);
    for bad in ["", "007", "+5", "-1", "12345", "1 ", "0x1", "1:2"] {
        assert!(kt.parse_name(bad).is_err(), "{bad:?}");
    }
    assert_eq!(kt.parse_name("0"), Ok(Key::int(0)));
    let st = KeyTy::str(8);
    for bad in ["", ".a", "A", "a-b", "$add", "abcdefghi", "a:b"] {
        assert!(st.parse_name(bad).is_err(), "{bad:?}");
    }
    assert_eq!(st.parse_name("a.b_0"), Ok(Key::str("a.b_0")));
}

fn census(p: &kit_pack::patch::Patch, out: &mut BTreeMap<&'static str, usize>) {
    use kit_pack::node::Node;
    use kit_pack::patch::Patch;
    let mut bump = |k: &'static str| *out.entry(k).or_default() += 1;
    match p {
        Patch::Set(Node::Prim(Value::Null)) => bump("set null"),
        Patch::Set(_) => bump("set"),
        Patch::Replace(Node::Struct(m)) if m.contains_key("shape") || m.contains_key("kind") => {
            bump("variant switch")
        }
        Patch::Replace(_) => bump("replace"),
        Patch::Unset => bump("unset"),
        Patch::Fields(m) => {
            bump("fields");
            m.values().for_each(|q| census(q, out));
        }
        Patch::SetOps { add, remove } => {
            if !add.is_empty() {
                bump("set add");
            }
            if !remove.is_empty() {
                bump("set remove");
            }
        }
        Patch::Cells(_) => bump("cells"),
        Patch::Table(tp) => {
            if !tp.add.is_empty() {
                bump("table add");
            }
            if !tp.delete.is_empty() {
                bump("table delete");
            }
            tp.edits.values().for_each(|q| census(q, out));
        }
    }
}

/// Non-vacuity: the generators behind the laws exercise every patch form and
/// every order-dependent outcome the laws talk about.
#[test]
fn laws_are_not_vacuous() {
    use kit_pack::compose::DocPatch;
    let mut forms = BTreeMap::new();
    let mut kinds: BTreeMap<String, usize> = BTreeMap::new();
    let mut disagreements = 0;
    for seed in 0..400u64 {
        let floats = if seed % 2 == 0 {
            FloatPolicy::Disallow
        } else {
            lenient()
        };
        let spec = spec(floats);
        let c = caps(seed % 3 == 0);
        let mut g = seeded(seed, floats, &c);
        let base = gen_pack(&spec, &mut g);
        let x = mutate_pack(&spec, &base, &mut g);
        for (name, doc) in &spec.docs {
            match diff_doc(doc, &base.docs[name], &x.docs[name], &c).expect("diff") {
                Some(DocPatch::File(p)) => census(&p, &mut forms),
                Some(DocPatch::Dir(files)) => {
                    for tp in files.values() {
                        census(&kit_pack::patch::Patch::Table(tp.clone()), &mut forms);
                    }
                }
                None => {}
            }
        }
        let pa = mod_from_mutation(&spec, &base, &mut g, "a");
        let pb = mod_from_mutation(&spec, &base, &mut g, "b");
        let ab = compose(&spec, &base, &[pa.clone(), pb.clone()], &c, Provenance::On);
        if let Ok(r) = &ab {
            for k in &r.conflicts {
                *kinds.entry(format!("{:?}", k.kind)).or_default() += 1;
            }
        }
        let swapped = [
            ModInput {
                id: "a".into(),
                ..pb
            },
            ModInput {
                id: "b".into(),
                ..pa
            },
        ];
        let ba = compose(&spec, &base, &swapped, &c, Provenance::On);
        let differ = match (&ab, &ba) {
            (Ok(x), Ok(y)) => x.pack != y.pack,
            (Ok(_), Err(_)) | (Err(_), Ok(_)) => true,
            _ => false,
        };
        disagreements += usize::from(differ);
    }
    println!("patch forms: {forms:?}");
    println!("conflict kinds: {kinds:?}");
    println!("order-dependent pairs: {disagreements}");
    for form in [
        "set",
        "set null",
        "replace",
        "variant switch",
        "unset",
        "fields",
        "set add",
        "set remove",
        "cells",
        "table add",
        "table delete",
    ] {
        assert!(
            forms.get(form).copied().unwrap_or(0) > 0,
            "never generated: {form}"
        );
    }
    for kind in [
        "UnorderedFieldConflict",
        "RedundantIdenticalWrite",
        "DeleteVsEditHazard",
    ] {
        assert!(
            kinds.get(kind).copied().unwrap_or(0) > 0,
            "never classified: {kind}"
        );
    }
    assert!(disagreements > 0, "no order-dependent pair generated");
}
