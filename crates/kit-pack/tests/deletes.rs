//! Two-tier deletes: a typo fails closed, a repeated delete is a typed
//! conflict, and history survives re-adds.

mod common;

use common::*;
use kit_pack::compose::{ComposeError, ModInput};
use kit_pack::error::{PatchErrorKind, Seg};
use kit_pack::key::Key;
use kit_pack::provenance::ConflictKind;
use proptest::prelude::*;
use serde_json::{Value, json};
use std::collections::BTreeSet;

fn items(id: &str, deps: &[&str], body: Value) -> ModInput {
    file_mod(id, deps, vec![("items", body)])
}

fn kinds(r: &kit_pack::compose::Composed) -> Vec<(ConflictKind, Option<u32>, u32)> {
    r.conflicts
        .iter()
        .map(|c| (c.kind, c.earlier, c.later))
        .collect()
}

fn setup() -> (kit_pack::ty::PackSpec, kit_pack::compose::Pack) {
    let spec = spec(lenient());
    let base = pack_of(
        &spec,
        vec![
            ("items", items_base()),
            ("monsters", monsters_base(lenient())),
            (
                "honors",
                json!([{"pick": ["north", 1]}, {"pick": ["north", 2]}, {"pick": ["south", 1]}]),
            ),
        ],
    );
    (spec, base)
}

#[test]
fn deleting_a_key_that_never_existed_fails_closed() {
    let (spec, base) = setup();
    let r = run(&spec, &base, &[items("a", &[], json!({"$delete": [70]}))]);
    let Err(ComposeError::Patch { error, .. }) = r else {
        panic!("expected a patch error: {r:?}");
    };
    assert_eq!(error.kind, PatchErrorKind::UnknownDeleteKey);
    // Like an existing `$add`, the key is reported under its directive.
    assert_eq!(
        error.path,
        [
            Seg::Doc("items".into()),
            Seg::Directive("$delete"),
            Seg::Key(Key::int(70))
        ]
    );
}

#[test]
fn deleting_a_deleted_key_is_a_redundant_delete_not_a_missing_record() {
    let (spec, base) = setup();
    let r = run(
        &spec,
        &base,
        &[
            items("a", &[], json!({"$delete": [7]})),
            items("b", &[], json!({"$delete": [7]})),
        ],
    )
    .unwrap();
    assert_eq!(kinds(&r), vec![(ConflictKind::RedundantDelete, Some(0), 1)]);
    assert_eq!(
        r.conflicts[0].path,
        vec![Seg::Doc("items".into()), Seg::Key(Key::int(7))]
    );
    let added = [
        items(
            "a",
            &[],
            json!({"$add": {"70": {"name": "Gem", "price": 5}}}),
        ),
        items("b", &["a"], json!({"$delete": [70]})),
        items("c", &["a"], json!({"$delete": [70]})),
    ];
    let r = run(&spec, &base, &added).unwrap();
    assert!(kinds(&r).contains(&(ConflictKind::RedundantDelete, Some(1), 2)));
}

#[test]
fn a_re_add_clears_delete_history() {
    let (spec, base) = setup();
    let seq = [
        items("a", &[], json!({"$delete": [7]})),
        items(
            "b",
            &["a"],
            json!({"$add": {"7": {"name": "New Sword", "price": 1}}}),
        ),
        items("c", &["b"], json!({"$delete": [7]})),
    ];
    let r = run(&spec, &base, &seq).unwrap();
    assert!(
        !r.conflicts
            .iter()
            .any(|c| c.kind == ConflictKind::RedundantDelete)
    );
    assert!(
        r.history
            .deleted_by(&[Seg::Doc("items".into())], &Key::int(7))
            == Some(2)
    );
}

/// A re-added base key leaves its base position and joins the added
/// records, which follow the surviving base order sorted by key.
#[test]
fn a_re_added_base_key_moves_to_the_added_section() {
    let (spec, base) = setup();
    let seq = [
        items("a", &[], json!({"$delete": [1, 7]})),
        items(
            "b",
            &["a"],
            json!({"$add": {"7": {"name": "New Sword", "price": 1}, "2": {"name": "Rope", "price": 4}}}),
        ),
    ];
    let r = run(&spec, &base, &seq).unwrap();
    let ids: Vec<Value> = doc_value(&spec, &r, "items")
        .as_array()
        .unwrap()
        .iter()
        .map(|row| row["id"].clone())
        .collect();
    assert_eq!(ids, vec![json!(3), json!(2), json!(7)]);
}

#[test]
fn editing_a_deleted_record_names_the_deleter() {
    let (spec, base) = setup();
    let r = run(
        &spec,
        &base,
        &[
            items("a", &[], json!({"$delete": [7]})),
            items("b", &[], json!({"7": {"price": 1}})),
        ],
    );
    assert_eq!(
        kind_of(r),
        PatchErrorKind::EditOfDeletedRecord { deleted_by: 0 }
    );
    assert_eq!(
        kind_of(run(
            &spec,
            &base,
            &[items("a", &[], json!({"8": {"price": 1}}))]
        )),
        PatchErrorKind::UnknownKey
    );
}

#[test]
fn deleting_an_edited_record_is_a_hazard_unless_ordered() {
    let (spec, base) = setup();
    let edit = items("a", &[], json!({"7": {"price": 1}}));
    let r = run(
        &spec,
        &base,
        &[edit.clone(), items("b", &[], json!({"$delete": [7]}))],
    )
    .unwrap();
    assert_eq!(
        kinds(&r),
        vec![(ConflictKind::DeleteVsEditHazard, Some(0), 1)]
    );
    let r = run(
        &spec,
        &base,
        &[edit, items("b", &["a"], json!({"$delete": [7]}))],
    )
    .unwrap();
    assert_eq!(
        kinds(&r),
        vec![(ConflictKind::IntentionalOverride, Some(0), 1)]
    );
}

#[test]
fn one_patch_cannot_edit_add_and_delete_one_key() {
    let (spec, base) = setup();
    let cases = [
        (
            json!({"7": {"price": 1}, "$delete": [7]}),
            PatchErrorKind::EditAndDelete,
        ),
        (
            json!({"9": {"price": 1}, "$add": {"9": {"name": "x", "price": 1}}}),
            PatchErrorKind::EditAndAdd,
        ),
        (
            json!({"$add": {"9": {"name": "x", "price": 1}}, "$delete": [9]}),
            PatchErrorKind::AddAndDelete,
        ),
        (
            json!({"$add": {"7": {"name": "x", "price": 1}}}),
            PatchErrorKind::AddExisting { added_by: None },
        ),
        (json!({"$delete": [7, 7]}), PatchErrorKind::DuplicateElement),
        (
            json!({"$delete": []}),
            PatchErrorKind::EmptyDirective("$delete"),
        ),
    ];
    for (body, kind) in cases {
        assert_eq!(kind_of(run(&spec, &base, &[items("a", &[], body)])), kind);
    }
    let twice = [
        items("a", &[], json!({"$add": {"9": {"name": "x", "price": 1}}})),
        items("b", &[], json!({"$add": {"9": {"name": "y", "price": 2}}})),
    ];
    assert_eq!(
        kind_of(run(&spec, &base, &twice)),
        PatchErrorKind::AddExisting { added_by: Some(0) }
    );
}

#[test]
fn dense_tables_change_only_at_the_tail() {
    let (spec, base) = setup();
    let honors = |body: Value| file_mod("a", &[], vec![("honors", body)]);
    assert_eq!(
        kind_of(run(&spec, &base, &[honors(json!({"$delete": [0]}))])),
        PatchErrorKind::DenseTail
    );
    assert!(run(&spec, &base, &[honors(json!({"$delete": [1, 2]}))]).is_ok());
    assert!(
        run(
            &spec,
            &base,
            &[honors(json!({"$add": {"3": {"pick": ["south", 2]}}}))]
        )
        .is_ok()
    );
    assert_eq!(
        kind_of(run(
            &spec,
            &base,
            &[honors(json!({"$add": {"5": {"pick": ["south", 2]}}}))]
        )),
        PatchErrorKind::DenseGap
    );
    let r = run(
        &spec,
        &base,
        &[file_mod(
            "m",
            &[],
            vec![(
                "monsters",
                json!({"monsters": {"slime": {"phases": {"$delete": [0]}}}}),
            )],
        )],
    );
    assert_eq!(kind_of(r), PatchErrorKind::DenseTail);
}

#[derive(Debug, Clone)]
enum Op {
    Add(i64),
    Delete(i64),
}

fn op() -> impl Strategy<Value = Op> {
    prop_oneof![(0i64..6).prop_map(Op::Add), (0i64..6).prop_map(Op::Delete)]
}

proptest! {
    #![proptest_config(config(512))]

    /// Two-tier delete invariants against a reference model, one op per mod.
    #[test]
    fn delete_history_matches_model(ops in proptest::collection::vec(op(), 1..8)) {
        let (spec, _) = setup();
        let base = pack_of(&spec, vec![("items", json!([{"id": 0, "name": "a", "price": 1}, {"id": 1, "name": "b", "price": 1}]))]);
        let mut present: BTreeSet<i64> = BTreeSet::from([0, 1]);
        let mut deleted: BTreeSet<i64> = BTreeSet::new();
        let mut mods = Vec::new();
        for (i, op) in ops.iter().enumerate() {
            let id = format!("m{i:02}");
            let deps: Vec<String> = mods.iter().map(|m: &ModInput| m.id.clone()).collect();
            let body = match op {
                Op::Add(k) => json!({"$add": {k.to_string(): {"name": "n", "price": 2}}}),
                Op::Delete(k) => json!({"$delete": [k]}),
            };
            let mut m = items(&id, &[], body);
            m.depends = deps;
            mods.push(m);
            let result = run(&spec, &base, &mods);
            let expect: Result<Option<ConflictKind>, PatchErrorKind> = match op {
                Op::Add(k) if present.contains(k) => Err(PatchErrorKind::AddExisting { added_by: None }),
                Op::Add(k) => { present.insert(*k); deleted.remove(k); Ok(None) }
                Op::Delete(k) if present.contains(k) => { present.remove(k); deleted.insert(*k); Ok(None) }
                Op::Delete(k) if deleted.contains(k) => Ok(Some(ConflictKind::RedundantDelete)),
                Op::Delete(_) => Err(PatchErrorKind::UnknownDeleteKey),
            };
            match (expect, result) {
                (Ok(conflict), Ok(r)) => {
                    let last = u32::try_from(mods.len() - 1).unwrap();
                    let got: Vec<ConflictKind> = r.conflicts.iter().filter(|c| c.later == last && c.kind == ConflictKind::RedundantDelete).map(|c| c.kind).collect();
                    prop_assert_eq!(got, conflict.into_iter().collect::<Vec<_>>());
                    let keys: BTreeSet<i64> = match &r.pack.docs["items"] { kit_pack::node::Node::Table(t) => t.rows.keys().filter_map(Key::as_int).collect(), _ => BTreeSet::new() };
                    prop_assert_eq!(&keys, &present);
                }
                (Err(kind), Err(ComposeError::Patch { error, .. })) => {
                    let same = match (&kind, &error.kind) {
                        (PatchErrorKind::AddExisting { .. }, PatchErrorKind::AddExisting { .. }) => true,
                        (a, b) => a == b,
                    };
                    prop_assert!(same, "{:?} vs {:?}", kind, error.kind);
                    mods.pop();
                }
                (e, r) => prop_assert!(false, "model {:?} vs engine {:?}", e, r.map(|c| c.conflicts)),
            }
        }
    }
}
