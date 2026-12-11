//! Resolver edges the scenario matrix does not reach: rules naming their own
//! pack, no root at all, conflicts both packs declare, rows of a plan that
//! is not ready, and a rule graph whose depth-first walk meets a finished
//! component.

mod matrix;

use kit_pack::resolver::{
    Candidate, Edge, EdgeKind, ModInfo, PlanError, PlanStatus, ResolveInput, ResolvedPlan,
    RowState, Strategy, resolve,
};
use matrix::{M, id, saved};

const BOTH: [Strategy; 2] = [Strategy::Lexicographic, Strategy::MinimalDisplacement];

fn run(root: Option<&ModInfo>, mods: Vec<M>, entries: &str, strategy: Strategy) -> ResolvedPlan {
    let candidates: Vec<Candidate> = mods.into_iter().map(|m| Candidate::Valid(m.0)).collect();
    resolve(
        &ResolveInput {
            default_root: root,
            candidates: &candidates,
            entries: &saved(entries),
        },
        strategy,
    )
}

fn cycles(plan: &ResolvedPlan) -> Vec<&Vec<Edge>> {
    plan.errors
        .iter()
        .filter_map(|e| match e {
            PlanError::RuleCycle { edges } => Some(edges),
            _ => None,
        })
        .collect()
}

#[test]
fn a_rule_naming_its_own_pack_is_a_cycle_under_both_strategies() {
    let base = M::base().0;
    let selfish = [
        (M::overlay("a").after("a"), EdgeKind::LoadAfter),
        (M::overlay("a").before("a"), EdgeKind::LoadBefore),
        (M::overlay("a").requires("a", "*"), EdgeKind::Requires),
    ];
    for strategy in BOTH {
        for (m, kind) in &selfish {
            let plan = run(
                Some(&base),
                vec![M(m.0.clone()), M::overlay("b")],
                "a b",
                strategy,
            );
            assert_eq!(plan.status, PlanStatus::Blocked, "{strategy:?} {kind:?}");
            assert_eq!(
                cycles(&plan),
                [&vec![Edge {
                    from: id("a"),
                    to: id("a"),
                    kind: *kind,
                }]],
                "{strategy:?}"
            );
            assert!(plan.load_order.is_empty());
        }
    }
}

#[test]
fn no_root_blocks_the_plan() {
    for strategy in BOTH {
        let plan = run(None, vec![M::overlay("a")], "a", strategy);
        assert_eq!(plan.status, PlanStatus::Blocked);
        assert!(plan.root.is_none());
        assert!(
            plan.errors.iter().any(|e| matches!(e, PlanError::NoRoot)),
            "{:?}",
            plan.errors
        );
    }
}

#[test]
fn a_conflict_both_packs_declare_is_reported_once() {
    let base = M::base().0;
    let plan = run(
        Some(&base),
        vec![
            M::overlay("a").conflicts("b", "*"),
            M::overlay("b").conflicts("a", "*"),
        ],
        "a b",
        Strategy::MinimalDisplacement,
    );
    assert_eq!(plan.status, PlanStatus::Blocked);
    assert_eq!(plan.conflicts.len(), 1, "{:?}", plan.conflicts);
    assert_eq!(plan.conflicts[0].declared_by, id("a"));
    assert_eq!(plan.conflicts[0].other, id("b"));
}

#[test]
fn rows_of_a_plan_that_is_not_ready_keep_the_saved_order_and_wait() {
    let base = M::base().0;
    // `a` must follow `b`, so the saved order needs a reorder.
    for strategy in BOTH {
        let plan = run(
            Some(&base),
            vec![M::overlay("a").after("b"), M::overlay("b"), M::overlay("c")],
            "a ~c b",
            strategy,
        );
        assert_eq!(plan.status, PlanStatus::NeedsReorder);
        let rows: Vec<(String, RowState)> = plan
            .rows
            .iter()
            .map(|r| (r.id.as_ref().expect("id").to_string(), r.state))
            .collect();
        assert_eq!(
            rows,
            [
                ("base".to_owned(), RowState::Root),
                ("a".to_owned(), RowState::Waiting),
                ("c".to_owned(), RowState::Disabled),
                ("b".to_owned(), RowState::Waiting),
            ],
            "{strategy:?}"
        );
    }
}

#[test]
fn a_rule_into_a_finished_component_is_not_a_cycle() {
    // The walk from `p` finishes `a` first, then meets it again from `b`
    // (`a` loads after `b`): a cross edge, not a back edge.
    let base = M::base().0;
    for strategy in BOTH {
        let plan = run(
            Some(&base),
            vec![
                M::overlay("p"),
                M::overlay("a").after("p").after("b"),
                M::overlay("b").after("p"),
            ],
            "p a b",
            strategy,
        );
        assert!(cycles(&plan).is_empty(), "{:?}", plan.errors);
        assert_eq!(plan.status, PlanStatus::NeedsReorder, "{strategy:?}");
        let fixed = plan.suggestion.expect("suggestion").entries;
        let order: Vec<String> = fixed.iter().map(|e| e.id.to_string()).collect();
        assert_eq!(order, ["p", "b", "a"]);
    }
}
