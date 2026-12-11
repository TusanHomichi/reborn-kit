//! conflict classification and provenance.

mod common;

use common::*;
use kit_pack::compose::{Provenance, compose};
use kit_pack::error::Seg;
use kit_pack::key::Key;
use kit_pack::provenance::{ConflictKind, Policy, Severity};
use serde_json::{Map, Value, json};

fn setup() -> (kit_pack::ty::PackSpec, kit_pack::compose::Pack) {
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

fn kinds(r: &kit_pack::compose::Composed) -> Vec<ConflictKind> {
    r.conflicts.iter().map(|c| c.kind).collect()
}

fn hp_path() -> Vec<Seg> {
    vec![
        Seg::Doc("monsters".into()),
        Seg::Field("monsters".into()),
        Seg::Key(Key::str("slime")),
        Seg::Field("hp".into()),
    ]
}

#[test]
fn unordered_writes_conflict_and_dependencies_make_them_intentional() {
    let (spec, base) = setup();
    let a = patch_monster("slime", "a", &[], json!({"hp": 10}));
    let b = patch_monster("slime", "b", &[], json!({"hp": 20}));
    let r = run(&spec, &base, &[a.clone(), b]).unwrap();
    assert_eq!(kinds(&r), vec![ConflictKind::UnorderedFieldConflict]);
    assert_eq!(r.conflicts[0].path, hp_path());
    assert_eq!(
        monster(&spec, &r, "slime")["hp"],
        json!(20),
        "load order is id order"
    );
    let b = patch_monster("slime", "b", &["a"], json!({"hp": 20}));
    let r = run(&spec, &base, &[a.clone(), b]).unwrap();
    assert_eq!(kinds(&r), vec![ConflictKind::IntentionalOverride]);
    let same = patch_monster("slime", "b", &[], json!({"hp": 10}));
    let r = run(&spec, &base, &[a, same]).unwrap();
    assert_eq!(kinds(&r), vec![ConflictKind::RedundantIdenticalWrite]);
}

#[test]
fn whole_value_writes_overlap_their_descendants() {
    let (spec, base) = setup();
    let a = patch_monster(
        "slime",
        "a",
        &[],
        json!({"stats": {"$replace": {"atk": 1}}}),
    );
    let b = patch_monster("slime", "b", &[], json!({"stats": {"atk": 2}}));
    let r = run(&spec, &base, &[a.clone(), b.clone()]).unwrap();
    assert_eq!(kinds(&r), vec![ConflictKind::UnorderedFieldConflict]);
    let r = run(
        &spec,
        &base,
        &[
            kit_pack::compose::ModInput {
                id: "a".into(),
                ..b
            },
            kit_pack::compose::ModInput {
                id: "b".into(),
                ..a
            },
        ],
    )
    .unwrap();
    assert_eq!(kinds(&r), vec![ConflictKind::UnorderedFieldConflict]);
    let add = file_mod(
        "a",
        &[],
        vec![(
            "items",
            json!({"$add": {"70": {"name": "Gem", "price": 5}}}),
        )],
    );
    let edit = file_mod("b", &[], vec![("items", json!({"70": {"price": 6}}))]);
    let r = run(&spec, &base, &[add.clone(), edit]).unwrap();
    assert_eq!(
        kinds(&r),
        vec![ConflictKind::UnorderedFieldConflict],
        "editing another mod's record needs a dependency"
    );
    let edit = file_mod("b", &["a"], vec![("items", json!({"70": {"price": 6}}))]);
    assert_eq!(
        kinds(&run(&spec, &base, &[add, edit]).unwrap()),
        vec![ConflictKind::IntentionalOverride]
    );
}

#[test]
fn provenance_touches_only_written_paths_and_names_writers() {
    let spec = spec(lenient());
    for size in [10, 1000] {
        let mut monsters = Map::new();
        let template = monsters_base(lenient())["monsters"]["bat"].clone();
        for i in 0..size {
            monsters.insert(format!("m{i}"), template.clone());
        }
        monsters.insert(
            "slime".into(),
            monsters_base(lenient())["monsters"]["slime"].clone(),
        );
        let base = pack_of(
            &spec,
            vec![(
                "monsters",
                json!({"version": 1, "monsters": Value::Object(monsters)}),
            )],
        );
        let a = patch_monster(
            "slime",
            "a",
            &[],
            json!({"hp": 11, "tags": {"$add": ["x"]}, "aoe": {"radius_px": 3}}),
        );
        let b = patch_monster("m1", "b", &[], json!({"name": "Renamed"}));
        let r = run(&spec, &base, &[a, b]).unwrap();
        let ledger = r.ledger.as_ref().expect("provenance on");
        assert_eq!(
            ledger.paths(),
            4,
            "one entry per written path, independent of base size {size}"
        );
        assert_eq!(
            r.history.len(),
            1,
            "history holds only the one set addition"
        );
        assert_eq!(ledger.last_writer(&hp_path()), Some(0));
        let mut untouched = hp_path();
        untouched[2] = Seg::Key(Key::str("m0"));
        assert_eq!(
            ledger.last_writer(&untouched),
            None,
            "base fields carry no provenance"
        );
        let off = compose(
            &spec,
            &base,
            &[patch_monster("slime", "a", &[], json!({"hp": 11}))],
            &caps(true),
            Provenance::Off,
        )
        .unwrap();
        assert!(off.ledger.is_none());
        assert_eq!(off.pack.docs["monsters"], {
            let on = compose(
                &spec,
                &base,
                &[patch_monster("slime", "a", &[], json!({"hp": 11}))],
                &caps(true),
                Provenance::On,
            )
            .unwrap();
            on.pack.docs["monsters"].clone()
        });
    }
}

#[test]
fn default_policy_blocks_only_order_hazards() {
    let p = Policy::default();
    assert_eq!(
        p.severity(ConflictKind::UnorderedFieldConflict),
        Severity::Error
    );
    assert_eq!(
        p.severity(ConflictKind::DeleteVsEditHazard),
        Severity::Error
    );
    assert_eq!(p.severity(ConflictKind::RedundantDelete), Severity::Warn);
    assert_eq!(
        p.severity(ConflictKind::RedundantIdenticalWrite),
        Severity::Info
    );
    assert_eq!(
        p.severity(ConflictKind::IntentionalOverride),
        Severity::Info
    );
}
