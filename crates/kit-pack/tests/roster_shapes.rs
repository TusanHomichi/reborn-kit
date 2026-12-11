//! The five sports-roster shapes as generic constraints: per-slot schemas,
//! closed ladders, aggregate byte budgets, post-merge typed references, and
//! read-only or capability-gated fields. All values are synthetic.

mod common;

use common::*;
use kit_pack::compose::{ComposeError, Provenance, compose};
use kit_pack::constraints::{CheckCx, Violation, check};
use kit_pack::error::PatchErrorKind;
use kit_pack::error::Seg;
use kit_pack::key::{Atom, Key};
use serde_json::{Value, json};

fn roster() -> Value {
    json!([
        {"arm": 9, "accuracy": 15}, {"arm": 21, "accuracy": 3},
        {"speed": 27, "hands": 33}, {"speed": 3, "hands": 3}, {"speed": 93, "hands": 9},
        {"kick_power": 45}
    ])
}

fn squads() -> Value {
    json!({"north:1": {"player_name": "Ada Ames"}, "north:2": {"player_name": "Bo Bell"}, "south:1": {"player_name": "Cy Cole"}})
}

fn setup() -> (kit_pack::ty::PackSpec, kit_pack::compose::Pack) {
    let spec = spec(lenient());
    let base = pack_of(
        &spec,
        vec![
            ("roster", roster()),
            ("squads", squads()),
            (
                "honors",
                json!([{"pick": ["north", 1]}, {"pick": ["south", 1]}]),
            ),
            ("items", items_base()),
            ("monsters", monsters_base(lenient())),
        ],
    );
    (spec, base)
}

fn post_merge(spec: &kit_pack::ty::PackSpec, r: &kit_pack::compose::Composed) -> Vec<Violation> {
    check(&CheckCx {
        spec,
        pack: &r.pack,
        history: &r.history,
        ledger: r.ledger.as_ref(),
        order: &r.order,
    })
}

#[test]
fn slot_keyed_rows_take_their_schema_from_the_slot() {
    let (spec, base) = setup();
    let roster = |body: Value| file_mod("a", &[], vec![("roster", body)]);
    let r = run(
        &spec,
        &base,
        &[roster(json!({"0": {"arm": 15}, "5": {"kick_power": 51}}))],
    )
    .unwrap();
    assert_eq!(doc_value(&spec, &r, "roster")[5], json!({"kick_power": 51}));
    assert_eq!(
        kind_of(run(&spec, &base, &[roster(json!({"0": {"speed": 9}}))])),
        PatchErrorKind::UnknownField("speed".into())
    );
    assert_eq!(
        kind_of(run(&spec, &base, &[roster(json!({"6": {"speed": 9}}))])),
        PatchErrorKind::NoSuchSlot
    );
    assert_eq!(
        kind_of(run(
            &spec,
            &base,
            &[roster(json!({"$add": {"6": {"speed": 9}}}))]
        )),
        PatchErrorKind::AddNotAllowed
    );
    let wrong_shape = kit_pack::compose::decode_doc(
        &spec.docs["roster"],
        &kit_pack::compose::DocWire::File(json!([{"speed": 9, "hands": 9}])),
    );
    assert_eq!(
        wrong_shape.unwrap_err().kind,
        PatchErrorKind::UnknownField("hands".into())
    );
}

#[test]
fn ladder_values_must_be_steps() {
    let (spec, base) = setup();
    let r = run(
        &spec,
        &base,
        &[file_mod(
            "a",
            &[],
            vec![("roster", json!({"0": {"arm": 10}}))],
        )],
    );
    assert_eq!(
        kind_of(r),
        PatchErrorKind::NotOnLadder {
            value: 10,
            below: Some(9),
            above: Some(15)
        }
    );
    let r = run(
        &spec,
        &base,
        &[file_mod(
            "a",
            &[],
            vec![("roster", json!({"0": {"arm": 100}}))],
        )],
    );
    assert_eq!(
        kind_of(r),
        PatchErrorKind::NotOnLadder {
            value: 100,
            below: Some(93),
            above: None
        }
    );
}

#[test]
fn aggregate_budget_names_every_contributor_and_its_writer() {
    let (spec, base) = setup();
    let ok = run(&spec, &base, &[]).unwrap();
    assert!(post_merge(&spec, &ok).is_empty());
    let a = file_mod(
        "a",
        &[],
        vec![(
            "squads",
            json!({"north:2": {"player_name": "Bartholomew Bell"}}),
        )],
    );
    let b = file_mod(
        "b",
        &[],
        vec![(
            "squads",
            json!({"$add": {"south:2": {"player_name": "Di Dunn"}}}),
        )],
    );
    let r = run(&spec, &base, &[a, b]).unwrap();
    let v = post_merge(&spec, &r);
    let [
        Violation::BudgetExceeded {
            total,
            max,
            contributors,
            ..
        },
    ] = v.as_slice()
    else {
        panic!("{v:?}")
    };
    assert_eq!((*total, *max), (17 + 9 + 8 + 8, 40));
    let named: Vec<(String, u64, Option<String>)> = contributors
        .iter()
        .map(|c| match c.at.as_slice() {
            [.., Seg::Key(key), Seg::Field(_)] => (key.name(), c.bytes, c.writer.clone()),
            at => panic!("{at:?}"),
        })
        .collect();
    assert_eq!(
        named,
        vec![
            ("north:2".into(), 17, Some("a".into())),
            ("north:1".into(), 9, None),
            ("south:1".into(), 8, None),
            ("south:2".into(), 8, Some("b".into())),
        ]
    );
}

#[test]
fn references_are_checked_after_every_mod_applies() {
    let (spec, base) = setup();
    let del = file_mod(
        "a",
        &[],
        vec![("squads", json!({"$delete": [["south", 1]]}))],
    );
    let r = run(&spec, &base, std::slice::from_ref(&del)).unwrap();
    assert_eq!(
        post_merge(&spec, &r),
        vec![Violation::DanglingRef {
            at: vec![
                kit_pack::error::Seg::Doc("honors".into()),
                kit_pack::error::Seg::Key(Key::int(1)),
                kit_pack::error::Seg::Field("pick".into())
            ],
            table: "squads".into(),
            key: Key(vec![Atom::Str("south".into()), Atom::Int(1)]),
            deleted_by: Some("a".into()),
        }]
    );
    let readd = file_mod(
        "b",
        &["a"],
        vec![(
            "squads",
            json!({"$add": {"south:1": {"player_name": "Ed"}}}),
        )],
    );
    assert!(
        post_merge(&spec, &run(&spec, &base, &[del, readd]).unwrap()).is_empty(),
        "a later mod can repair it"
    );
    let loot = patch_monster("slime", "a", &[], json!({"loot": 999, "drops": [1, 3]}));
    let v = post_merge(&spec, &run(&spec, &base, &[loot]).unwrap());
    assert!(
        matches!(
            v.as_slice(),
            [Violation::DanglingRef {
                deleted_by: None,
                ..
            }]
        ),
        "{v:?}"
    );
}

#[test]
fn read_only_and_capability_fields() {
    let (spec, base) = setup();
    let r = run(
        &spec,
        &base,
        &[patch_monster("slime", "a", &[], json!({"formation": 4}))],
    );
    assert_eq!(
        kind_of(r),
        PatchErrorKind::ReadOnlyField("formation".into())
    );
    let mut whole = monsters_base(lenient())["monsters"]["slime"].clone();
    whole.as_object_mut().unwrap().remove("formation");
    whole["hp"] = json!(99);
    let r = run(
        &spec,
        &base,
        &[patch_monster(
            "slime",
            "a",
            &[],
            json!({"$replace": whole.clone()}),
        )],
    )
    .unwrap();
    assert_eq!(
        monster(&spec, &r, "slime")["formation"],
        json!(3),
        "replace carries the read-only value"
    );
    whole["formation"] = json!(3);
    let r = run(
        &spec,
        &base,
        &[patch_monster("slime", "a", &[], json!({"$replace": whole}))],
    );
    assert_eq!(
        kind_of(r),
        PatchErrorKind::ReadOnlyField("formation".into()),
        "even an unchanged value may not be written"
    );

    let gated = patch_monster("slime", "a", &[], json!({"ai_script": 4}));
    let r = run(&spec, &base, std::slice::from_ref(&gated));
    assert!(
        matches!(kind_of(r), PatchErrorKind::MissingCapability { .. }),
        "the mod must declare it"
    );
    let mut declared = gated;
    declared.requires = vec![CAP.into()];
    assert_eq!(
        monster(
            &spec,
            &run(&spec, &base, &[declared.clone()]).unwrap(),
            "slime"
        )["ai_script"],
        json!(4)
    );
    let r = compose(&spec, &base, &[declared], &caps(false), Provenance::On);
    assert!(
        matches!(r, Err(ComposeError::MissingHostCapability { .. })),
        "and the host must provide it"
    );
}
