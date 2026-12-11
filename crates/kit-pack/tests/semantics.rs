//! semantics by example: tagged unions, directives, number policy, sets
//! and grids.

mod common;

use common::*;
use kit_pack::error::{Expected, PatchErrorKind};
use kit_pack::num::FloatPolicy;
use kit_pack::provenance::ConflictKind;
use kit_pack::ty::{DocSpec, Extras, FieldDef, Layout, PackSpec, SpecProblem, Ty, validate_spec};
use serde_json::json;
use std::collections::BTreeMap;

fn setup() -> (PackSpec, kit_pack::compose::Pack) {
    let spec = spec(lenient());
    let base = pack_of(
        &spec,
        vec![
            ("monsters", monsters_base(lenient())),
            ("items", items_base()),
        ],
    );
    (spec, base)
}

#[test]
fn naming_a_new_tag_replaces_the_whole_union() {
    let (spec, base) = setup();
    let r = run(
        &spec,
        &base,
        &[patch_monster(
            "slime",
            "a",
            &[],
            json!({"aoe": {"shape": "line", "width_px": 3}}),
        )],
    )
    .unwrap();
    assert_eq!(
        monster(&spec, &r, "slime")["aoe"],
        json!({"shape": "line", "width_px": 3})
    );
    let r = run(
        &spec,
        &base,
        &[patch_monster(
            "slime",
            "a",
            &[],
            json!({"trigger": {"kind": "on_defeat"}}),
        )],
    )
    .unwrap();
    assert_eq!(
        monster(&spec, &r, "slime")["trigger"],
        json!({"kind": "on_defeat"})
    );
}

#[test]
fn naming_the_tag_requires_a_complete_variant() {
    let (spec, base) = setup();
    let r = run(
        &spec,
        &base,
        &[patch_monster(
            "slime",
            "a",
            &[],
            json!({"aoe": {"shape": "line"}}),
        )],
    );
    assert_eq!(kind_of(r), PatchErrorKind::MissingField("width_px".into()));
    let r = run(
        &spec,
        &base,
        &[patch_monster(
            "slime",
            "a",
            &[],
            json!({"aoe": {"shape": "cone"}}),
        )],
    );
    assert_eq!(kind_of(r), PatchErrorKind::UnknownVariant("cone".into()));
}

#[test]
fn untagged_union_patches_edit_only_the_current_variant() {
    let (spec, base) = setup();
    let r = run(
        &spec,
        &base,
        &[patch_monster(
            "slime",
            "a",
            &[],
            json!({"aoe": {"radius_px": 40}}),
        )],
    )
    .unwrap();
    assert_eq!(
        monster(&spec, &r, "slime")["aoe"],
        json!({"shape": "circle", "radius_px": 40})
    );
    let r = run(
        &spec,
        &base,
        &[patch_monster(
            "slime",
            "a",
            &[],
            json!({"aoe": {"width_px": 3}}),
        )],
    );
    assert_eq!(
        kind_of(r),
        PatchErrorKind::FieldNotInVariant("width_px".into())
    );
    let r = run(
        &spec,
        &base,
        &[patch_monster(
            "slime",
            "a",
            &[],
            json!({"aoe": {"radius_px": 1, "width_px": 2}}),
        )],
    );
    assert_eq!(kind_of(r), PatchErrorKind::FieldsSpanVariants);
}

#[test]
fn a_later_mod_cannot_patch_a_field_of_the_variant_an_earlier_mod_left() {
    let (spec, base) = setup();
    let a = patch_monster(
        "slime",
        "a",
        &[],
        json!({"aoe": {"shape": "line", "width_px": 3}}),
    );
    for deps in [&[][..], &["a"][..]] {
        let b = patch_monster("slime", "b", deps, json!({"aoe": {"radius_px": 5}}));
        assert_eq!(
            kind_of(run(&spec, &base, &[a.clone(), b])),
            PatchErrorKind::FieldNotInVariant("radius_px".into())
        );
    }
    let back = patch_monster(
        "slime",
        "b",
        &["a"],
        json!({"aoe": {"shape": "caster_ring", "radius_px": 7}}),
    );
    let r = run(&spec, &base, &[a, back]).unwrap();
    assert_eq!(
        monster(&spec, &r, "slime")["aoe"],
        json!({"shape": "caster_ring", "radius_px": 7})
    );
}

#[test]
fn replace_directive_and_null_on_nullable_union() {
    let (spec, base) = setup();
    let r = run(
        &spec,
        &base,
        &[patch_monster(
            "slime",
            "a",
            &[],
            json!({"aoe": {"$replace": {"shape": "all_screen"}}}),
        )],
    )
    .unwrap();
    assert_eq!(
        monster(&spec, &r, "slime")["aoe"],
        json!({"shape": "all_screen"})
    );
    let r = run(
        &spec,
        &base,
        &[patch_monster("slime", "a", &[], json!({"trigger": null}))],
    )
    .unwrap();
    assert_eq!(monster(&spec, &r, "slime")["trigger"], json!(null));
    let null_then_sparse = [
        patch_monster("slime", "a", &[], json!({"trigger": null})),
        patch_monster("slime", "b", &["a"], json!({"trigger": {"pct": 4}})),
    ];
    assert_eq!(
        kind_of(run(&spec, &base, &null_then_sparse)),
        PatchErrorKind::SparseOnAbsent
    );
}

#[test]
fn unset_and_null_are_different() {
    let (spec, base) = setup();
    let r = run(
        &spec,
        &base,
        &[patch_monster(
            "slime",
            "a",
            &[],
            json!({"nickname": {"$unset": true}}),
        )],
    )
    .unwrap();
    assert!(monster(&spec, &r, "slime").get("nickname").is_none());
    let r = run(
        &spec,
        &base,
        &[patch_monster("slime", "a", &[], json!({"nickname": null}))],
    )
    .unwrap();
    assert_eq!(
        monster(&spec, &r, "slime").get("nickname"),
        Some(&json!(null))
    );
    let r = run(
        &spec,
        &base,
        &[patch_monster(
            "slime",
            "a",
            &[],
            json!({"hp": {"$unset": true}}),
        )],
    );
    assert!(matches!(kind_of(r), PatchErrorKind::UnsetRequired(_)));
    let r = run(
        &spec,
        &base,
        &[patch_monster("slime", "a", &[], json!({"loot": null}))],
    );
    assert_eq!(kind_of(r), PatchErrorKind::WrongType(Expected::Integer));
    let r = run(
        &spec,
        &base,
        &[patch_monster(
            "slime",
            "a",
            &[],
            json!({"nickname": {"$unset": false}}),
        )],
    );
    assert_eq!(kind_of(r), PatchErrorKind::BadDirectiveValue("$unset"));
}

#[test]
fn replace_is_explicit_and_alone() {
    let (spec, base) = setup();
    let r = run(
        &spec,
        &base,
        &[patch_monster(
            "slime",
            "a",
            &[],
            json!({"stats": {"atk": 9}}),
        )],
    )
    .unwrap();
    assert_eq!(
        monster(&spec, &r, "slime")["stats"],
        json!({"atk": 9, "def": 2})
    );
    let r = run(
        &spec,
        &base,
        &[patch_monster(
            "slime",
            "a",
            &[],
            json!({"stats": {"$replace": {"atk": 9}}}),
        )],
    )
    .unwrap();
    assert_eq!(monster(&spec, &r, "slime")["stats"], json!({"atk": 9}));
    let r = run(
        &spec,
        &base,
        &[patch_monster(
            "slime",
            "a",
            &[],
            json!({"stats": {"$replace": {"atk": 9}, "def": 1}}),
        )],
    );
    assert_eq!(kind_of(r), PatchErrorKind::ReplaceNotAlone);
    let r = run(
        &spec,
        &base,
        &[patch_monster(
            "slime",
            "a",
            &[],
            json!({"stats": {"$merge": {}}}),
        )],
    );
    assert_eq!(
        kind_of(r),
        PatchErrorKind::UnknownDirective("$merge".into())
    );
}

#[test]
fn number_policy_is_per_document() {
    let strict = spec(FloatPolicy::Disallow);
    let base = pack_of(
        &strict,
        vec![("monsters", monsters_base(FloatPolicy::Disallow))],
    );
    for (raw, kind) in [
        (json!(10.0), Some(PatchErrorKind::IntegralFloat)),
        (json!(1e2), Some(PatchErrorKind::IntegralFloat)),
        (json!(10.5), Some(PatchErrorKind::NotAnInteger)),
        (json!(10), None),
    ] {
        let r = run(
            &strict,
            &base,
            &[patch_monster("slime", "a", &[], json!({ "hp": raw }))],
        );
        match kind {
            Some(k) => assert_eq!(kind_of(r), k),
            None => assert!(r.is_ok()),
        }
    }
    let (spec, base) = setup();
    let r = run(
        &spec,
        &base,
        &[patch_monster(
            "slime",
            "a",
            &[],
            json!({"hp": 1e2, "speed": 0.30000001192092896}),
        )],
    )
    .unwrap();
    let m = monster(&spec, &r, "slime");
    assert_eq!(m["hp"], json!(100));
    assert!(m["hp"].is_u64(), "integral float stored as an integer");
    assert_eq!(
        serde_json::to_string(&m["speed"]).unwrap(),
        "0.3",
        "f32 canonical spelling"
    );
    let r = run(
        &spec,
        &base,
        &[patch_monster("slime", "a", &[], json!({"hp": 10.5}))],
    );
    assert_eq!(kind_of(r), PatchErrorKind::NotAnInteger);
    let mut docs = BTreeMap::new();
    docs.insert(
        "d".to_owned(),
        DocSpec {
            root: strukt(vec![("x", FieldDef::req(Ty::Float { min: 0.0, max: 1.0 }))]),
            floats: FloatPolicy::Disallow,
            layout: Layout::File,
            extras: Extras::Refuse,
        },
    );
    let bad = PackSpec {
        docs,
        budgets: vec![],
    };
    assert_eq!(
        validate_spec(&bad).unwrap_err().problem,
        SpecProblem::BadFloat
    );
}

#[test]
fn set_operations_commute_and_classify() {
    let (spec, base) = setup();
    let a = patch_monster("slime", "a", &[], json!({"tags": {"$add": ["fast"]}}));
    let b = patch_monster("slime", "b", &[], json!({"tags": {"$add": ["slow"]}}));
    let ab = run(&spec, &base, &[a.clone(), b.clone()]).unwrap();
    let ba = run(
        &spec,
        &base,
        &[
            kit_pack::compose::ModInput {
                id: "a".into(),
                ..b.clone()
            },
            kit_pack::compose::ModInput {
                id: "b".into(),
                ..a.clone()
            },
        ],
    )
    .unwrap();
    assert_eq!(
        monster(&spec, &ab, "slime")["tags"],
        json!(["blob", "fast", "slow", "wet"])
    );
    assert_eq!(ab.pack, ba.pack);
    assert!(ab.conflicts.is_empty());
    let same = patch_monster("slime", "b", &[], json!({"tags": {"$add": ["fast"]}}));
    let r = run(&spec, &base, &[a.clone(), same]).unwrap();
    assert_eq!(
        r.conflicts
            .iter()
            .map(|c| (c.kind, c.earlier))
            .collect::<Vec<_>>(),
        vec![(ConflictKind::RedundantIdenticalWrite, Some(0))]
    );
    let remove = patch_monster("slime", "b", &[], json!({"tags": {"$remove": ["fast"]}}));
    let r = run(&spec, &base, &[a, remove]).unwrap();
    assert!(
        r.conflicts
            .iter()
            .any(|c| c.kind == ConflictKind::UnorderedFieldConflict)
    );
    let typo = patch_monster("slime", "a", &[], json!({"tags": {"$remove": ["blobb"]}}));
    assert_eq!(
        kind_of(run(&spec, &base, &[typo])),
        PatchErrorKind::UnknownSetElement
    );
    let twice = [
        patch_monster("slime", "a", &[], json!({"tags": {"$remove": ["wet"]}})),
        patch_monster("slime", "b", &[], json!({"tags": {"$remove": ["wet"]}})),
    ];
    let r = run(&spec, &base, &twice).unwrap();
    assert_eq!(
        r.conflicts.iter().map(|c| c.kind).collect::<Vec<_>>(),
        vec![ConflictKind::RedundantDelete]
    );
    let overlap = patch_monster(
        "slime",
        "a",
        &[],
        json!({"tags": {"$add": ["x"], "$remove": ["x"]}}),
    );
    assert_eq!(
        kind_of(run(&spec, &base, &[overlap])),
        PatchErrorKind::AddRemoveOverlap
    );
    let plain = patch_monster("slime", "a", &[], json!({"tags": ["x"]}));
    assert_eq!(
        kind_of(run(&spec, &base, &[plain])),
        PatchErrorKind::WrongType(Expected::Object)
    );
}

#[test]
fn sparse_grid_cells() {
    let (spec, base) = setup();
    let r = run(
        &spec,
        &base,
        &[patch_monster(
            "slime",
            "a",
            &[],
            json!({"arena": {"cells": [[1, 2, 7]]}}),
        )],
    )
    .unwrap();
    assert_eq!(
        monster(&spec, &r, "slime")["arena"],
        json!([[0, 0, 0], [0, 1, 7]])
    );
    let cases = [
        (
            json!({"cells": [[2, 0, 1]]}),
            PatchErrorKind::CellOutOfBounds,
        ),
        (
            json!({"cells": [[0, 0, 1], [0, 0, 2]]}),
            PatchErrorKind::DuplicateCell,
        ),
        (json!({"cells": [[0, 0, 16]]}), PatchErrorKind::OutOfRange),
        (
            json!({"cells": []}),
            PatchErrorKind::EmptyDirective("cells"),
        ),
    ];
    for (body, kind) in cases {
        assert_eq!(
            kind_of(run(
                &spec,
                &base,
                &[patch_monster("slime", "a", &[], json!({ "arena": body }))]
            )),
            kind
        );
    }
}
