//! Both tie-breakers across the scenario matrix, plus the properties
//! every plan must have.

mod matrix;

use kit_pack::manifest::PackKind;
use kit_pack::resolver::{
    EdgeKind, ModEntry, PlanStatus, ResolvedPlan, RowState, Strategy, move_entry, set_enabled,
};
use matrix::{Scenario, id, outcome, scenarios, table};

const BOTH: [Strategy; 2] = [Strategy::Lexicographic, Strategy::MinimalDisplacement];

fn plans() -> Vec<(Scenario, ResolvedPlan, ResolvedPlan)> {
    scenarios()
        .into_iter()
        .map(|s| {
            let a = s.run(Strategy::Lexicographic);
            let b = s.run(Strategy::MinimalDisplacement);
            (s, a, b)
        })
        .collect()
}

#[test]
fn the_matrix_has_at_least_fifteen_scenarios() {
    assert!(scenarios().len() >= 15);
}

#[test]
fn every_scenario_matches_its_recorded_outcome() {
    for (s, a, b) in plans() {
        assert_eq!(outcome(&a), s.expect_a, "A on {}", s.name);
        assert_eq!(outcome(&b), s.expect_b, "B on {}", s.name);
    }
}

#[test]
fn design_doc_carries_the_rendered_matrix() {
    let path = concat!(env!("CARGO_MANIFEST_DIR"), "/../../docs/DESIGN.md");
    let doc = std::fs::read_to_string(path).expect("DESIGN.md");
    let begin = "<!-- resolver-matrix:begin -->\n";
    let start = doc.find(begin).expect("begin marker") + begin.len();
    let end = doc[start..]
        .find("<!-- resolver-matrix:end -->")
        .expect("end marker")
        + start;
    assert_eq!(
        &doc[start..end],
        table(),
        "regenerate with `cargo run -p kit-pack --example resolver_matrix`"
    );
}

#[test]
fn suggestions_are_fixpoints() {
    for (s, a, b) in plans() {
        for plan in [a, b] {
            let Some(suggestion) = &plan.suggestion else {
                continue;
            };
            assert_eq!(plan.status, PlanStatus::NeedsReorder, "{}", s.name);
            for strategy in BOTH {
                let again = s.run_with(&suggestion.entries, strategy);
                assert_eq!(
                    again.status,
                    PlanStatus::Ready,
                    "{}: {}",
                    s.name,
                    outcome(&again)
                );
                assert_eq!(again.entries, suggestion.entries, "{}", s.name);
                assert!(again.adjustments.is_empty(), "{}", s.name);
            }
        }
    }
}

#[test]
fn ready_plans_are_idempotent() {
    for (s, a, b) in plans() {
        for (strategy, plan) in BOTH.into_iter().zip([a, b]) {
            if plan.status != PlanStatus::Ready {
                continue;
            }
            let again = s.run_with(&plan.entries, strategy);
            assert_eq!(again.load_order, plan.load_order, "{}", s.name);
            let only_root = again
                .adjustments
                .iter()
                .all(|adj| matches!(adj, kit_pack::resolver::Adjustment::RootReplaced { .. }));
            assert!(only_root, "{}: {:?}", s.name, again.adjustments);
        }
    }
}

#[test]
fn ready_load_orders_satisfy_every_rule() {
    for (s, a, b) in plans() {
        for plan in [a, b] {
            if plan.status != PlanStatus::Ready {
                continue;
            }
            let at = |x: &kit_pack::PackId| plan.load_order.iter().position(|y| y == x);
            for m in s.mods.iter().filter(|m| m.kind == PackKind::Overlay) {
                let Some(me) = at(&m.id) else { continue };
                let r = &m.relations;
                for dep in r.requires.keys().chain(&r.load_after) {
                    assert!(
                        at(dep).is_none_or(|d| d < me),
                        "{}: {dep} before {}",
                        s.name,
                        m.id
                    );
                }
                for later in &r.load_before {
                    assert!(
                        at(later).is_none_or(|d| d > me),
                        "{}: {} before {later}",
                        s.name,
                        m.id
                    );
                }
            }
        }
    }
}

#[test]
fn b_never_displaces_more_than_a() {
    for (s, a, b) in plans() {
        if let (Some(sa), Some(sb)) = (&a.suggestion, &b.suggestion) {
            assert!(
                sb.displacement.inversions <= sa.displacement.inversions,
                "{}",
                s.name
            );
        }
    }
}

#[test]
fn b_keeps_disabled_entries_in_place() {
    for (s, _, b) in plans() {
        let Some(suggestion) = &b.suggestion else {
            continue;
        };
        for (i, e) in b.entries.iter().enumerate().filter(|(_, e)| !e.enabled) {
            assert_eq!(&suggestion.entries[i], e, "{}", s.name);
        }
    }
}

#[test]
fn a_player_order_that_breaks_a_rule_is_refused_not_reordered() {
    let s = scenarios()
        .into_iter()
        .find(|s| s.name == "requires-reversed")
        .expect("scenario");
    for strategy in BOTH {
        let plan = s.run(strategy);
        assert_eq!(plan.status, PlanStatus::NeedsReorder);
        assert!(
            plan.load_order.is_empty(),
            "nothing loads until the player accepts"
        );
        assert_eq!(
            plan.entries, s.saved,
            "the saved order is left as the player made it"
        );
        let kinds: Vec<EdgeKind> = plan.violations[0].iter().map(|e| e.kind).collect();
        assert_eq!(kinds, [EdgeKind::Requires, EdgeKind::PlayerOrder]);
    }
}

#[test]
fn rows_cover_every_candidate_with_a_state() {
    for (s, _, b) in plans() {
        for m in &s.mods {
            assert!(
                b.rows.iter().any(|r| r.id.as_ref() == Some(&m.id)),
                "{}: {}",
                s.name,
                m.id
            );
        }
        for (source, claims) in &s.invalid {
            let rows: Vec<_> = b.rows.iter().filter(|r| r.source == *source).collect();
            let [row] = rows.as_slice() else {
                panic!("{}: one row for {source}: {rows:?}", s.name)
            };
            assert_eq!(row.state, RowState::Invalid, "{}", s.name);
            assert_eq!(row.id, claims.map(id), "{}", s.name);
        }
    }
    let s = scenarios()
        .into_iter()
        .find(|s| s.name == "total-conversion")
        .expect("scenario");
    let plan = s.run(Strategy::MinimalDisplacement);
    let state = |raw: &str| {
        plan.rows
            .iter()
            .find(|r| r.id == Some(id(raw)))
            .expect("row")
            .state
    };
    assert_eq!(state("base"), RowState::Replaced);
    assert_eq!(state("tc"), RowState::Root);
    assert_eq!(state("o"), RowState::Active { position: 1 });
}

#[test]
fn entry_helpers_edit_the_saved_list() {
    let mut entries: Vec<ModEntry> = matrix::saved("a b c");
    assert!(move_entry(&mut entries, &id("c"), 0));
    assert!(set_enabled(&mut entries, &id("b"), false));
    assert!(!set_enabled(&mut entries, &id("zz"), false));
    assert_eq!(entries, matrix::saved("c a ~b"));
}
